//! The docked sidebar explorer: an editable tree written with `:w`.

use std::fs;
use std::path::Path;

use minui::MouseButton;
use minui::prelude::input::Event;
use redox_core::EditorSession;

use super::TestWindow;
use super::support::{active_file_name, draw, keys, lock};
use crate::app::EditorState;
use crate::config::{ExplorerConfig, ExplorerLayout, SidebarPosition, TablineConfig};
use crate::event_loop::handle_editor_event;
use crate::ui::UiStyle;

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

fn sidebar_state(root: &Path, file: &str, position: SidebarPosition) -> EditorState {
    let root = fs::canonicalize(root).unwrap();
    let mut state = EditorState::new(EditorSession::open_initial_file(root.join(file)).unwrap());
    state.configure_explorer(ExplorerConfig {
        style: ExplorerLayout::Sidebar,
        sidebar_width: 24,
        sidebar_position: position,
        ..ExplorerConfig::default()
    });
    state.tabline = TablineConfig {
        enabled: true,
        hide_single_buffer: false,
    };
    state.set_sidebar_root_for_test(root);
    // As if dragged there, so the width doesn't fit the tree.
    state.resize_sidebar(24);
    state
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

fn names(state: &mut EditorState) -> Vec<String> {
    state
        .sidebar_rows_for_test()
        .into_iter()
        .map(|(_, name, _)| name)
        .collect()
}

/// Moves the tree's cursor to the line named `name`.
fn select(state: &mut EditorState, name: &str) {
    let index = names(state)
        .iter()
        .position(|row| row == name)
        .unwrap_or_else(|| panic!("{name} not in {:?}", names(state)));
    keys(state, "gg");
    if index > 0 {
        keys(state, &format!("{index}j"));
    }
    assert_eq!(
        state.sidebar_selected_name_for_test().as_deref(),
        Some(name)
    );
}

#[test]
fn sidebar_sits_above_a_full_width_status_line() {
    let _lock = lock();
    let directory = project();
    let mut state = sidebar_state(directory.path(), "README.md", SidebarPosition::Left);
    let unfocused = draw(&mut state, 80, 12);
    keys(&mut state, " e");
    assert!(state.sidebar_is_visible());
    assert!(state.sidebar_is_focused());

    let window = draw(&mut state, 80, 12);
    // The tab bar starts after the sidebar, whose edge stops above the status line.
    assert!(cells(&window, 0, 24, 80).contains("README.md"));
    let surface = Some(UiStyle::default().sidebar.text.bg);
    let editor_bg = Some(UiStyle::default().editor_text.bg);
    for row in 0..11 {
        assert_eq!(cells(&window, row, 22, 23), "▕", "row {row}");
        assert_eq!(window.backgrounds[row as usize][22], surface, "row {row}");
        assert_eq!(cells(&window, row, 23, 24), " ", "row {row}");
    }
    // A gap in the editor's colour separates the edge from the line numbers.
    assert_eq!(window.backgrounds[3][23], editor_bg);
    assert_eq!(
        window.backgrounds[0][23],
        Some(UiStyle::default().tabline.fill.bg)
    );
    // The status line runs from the left edge, under the sidebar.
    assert!(
        cells(&window, 11, 0, 10).contains("NORMAL"),
        "{}",
        window.row_text(11)
    );
    assert_ne!(window.backgrounds[11][2], surface);
    // Directories first, then files, with the open file revealed.
    let tree: Vec<String> = (1..5).map(|row| cells(&window, row, 0, 23)).collect();
    assert!(tree[0].contains("▸ docs/"), "{tree:?}");
    assert!(tree[1].contains("▸ src/"), "{tree:?}");
    assert!(tree[2].contains(".env"), "{tree:?}");
    assert!(tree[3].contains("README.md"), "{tree:?}");
    // The editor keeps its colours while the tree has focus, and its cursor
    // moves to the tree.
    assert!(cells(&window, 1, 24, 80).contains("# Project"));
    let code_x = 24 + cells(&window, 1, 24, 80).find('#').unwrap();
    assert_eq!(
        window.foregrounds[1][code_x],
        unfocused.foregrounds[1][code_x]
    );
    let cursor = window.cursor.expect("tree cursor");
    assert!(cursor.x < 23 && cursor.visible, "{cursor:?}");
}

#[test]
fn enter_and_dash_expand_collapse_and_open_files() {
    let _lock = lock();
    let directory = project();
    let mut state = sidebar_state(directory.path(), "README.md", SidebarPosition::Left);
    keys(&mut state, " e");
    select(&mut state, "src");
    keys(&mut state, "\n");
    assert_eq!(
        state.sidebar_rows_for_test()[1],
        (0, "src".to_string(), true)
    );
    // `l` and `h` are ordinary motions now.
    keys(&mut state, "jl");
    assert_eq!(
        state.sidebar_selected_name_for_test().as_deref(),
        Some("app")
    );
    // `-` returns to the parent directory and collapses it.
    keys(&mut state, "-");
    assert_eq!(
        state.sidebar_selected_name_for_test().as_deref(),
        Some("src")
    );
    assert!(!names(&mut state).contains(&"main.rs".to_string()));
    keys(&mut state, "\n");
    select(&mut state, "main.rs");
    keys(&mut state, "\n");
    assert_eq!(active_file_name(&state), "main.rs");
    assert!(
        !state.sidebar_is_focused(),
        "opening a file focuses the editor"
    );
    assert_eq!(state.tab_entries().len(), 2);
    // Buffer cycling never lands on the tree's buffer.
    for _ in 0..3 {
        keys(&mut state, ":bn\n");
        assert!(state.session.active_meta().path.is_some());
    }

    // `<leader>e` refocuses the sidebar, then closes it.
    keys(&mut state, " e");
    assert!(state.sidebar_is_focused());
    keys(&mut state, " e");
    assert!(!state.sidebar_is_visible());
}

#[test]
fn tree_edits_reshape_live_and_write_on_save() {
    let _lock = lock();
    let directory = project();
    let root = fs::canonicalize(directory.path()).unwrap();
    let mut state = sidebar_state(directory.path(), "README.md", SidebarPosition::Left);
    keys(&mut state, " e");
    select(&mut state, "src");
    keys(&mut state, "\n");

    // Rename: change the line's text.
    select(&mut state, "README.md");
    keys(&mut state, "ccNOTES.md\x1b");
    // Create: `o` below an expanded directory starts a line inside it.
    select(&mut state, "src");
    keys(&mut state, "olib.rs\x1b");
    let rows = state.sidebar_rows_for_test();
    let lib = rows.iter().find(|(_, name, _)| name == "lib.rs").unwrap();
    assert_eq!(lib.0, 1, "{rows:?}");
    // Move: putting `.env` below `main.rs` nests it in `src` before anything is written.
    select(&mut state, ".env");
    keys(&mut state, "dd");
    select(&mut state, "main.rs");
    keys(&mut state, "p");
    let rows = state.sidebar_rows_for_test();
    let env = rows.iter().find(|(_, name, _)| name == ".env").unwrap();
    assert_eq!(env.0, 1, "{rows:?}");
    assert!(root.join(".env").exists(), "nothing changes before :w");
    let window = draw(&mut state, 80, 14);
    assert!(
        window.row_text(0).contains('●'),
        "header marks unsaved edits"
    );

    // Quitting the sidebar keeps the edits until they are written or undone.
    keys(&mut state, ":q\n");
    assert!(state.sidebar_is_visible());
    keys(&mut state, ":w\n");
    assert!(root.join("NOTES.md").is_file());
    assert!(!root.join("README.md").exists());
    assert!(root.join("src/lib.rs").is_file());
    assert_eq!(
        fs::read_to_string(root.join("src/.env")).unwrap(),
        "KEY=value\n"
    );
    // The open README follows its rename.
    assert!(
        state
            .session
            .summaries()
            .iter()
            .any(|summary| summary.display_name.ends_with("NOTES.md")),
        "{:?}",
        state.session.summaries()
    );
    // The tree is rebuilt from disk, sorted, with `src/` still open.
    assert_eq!(
        state.sidebar_text_for_test(),
        "docs/\nsrc/\n  app/\n  .env\n  lib.rs\n  main.rs\nNOTES.md"
    );
    let window = draw(&mut state, 80, 14);
    assert!(!window.row_text(0).contains('●'));
}

#[test]
fn deleting_lines_asks_before_removing_files() {
    let _lock = lock();
    let directory = project();
    let root = fs::canonicalize(directory.path()).unwrap();
    let mut state = sidebar_state(directory.path(), "README.md", SidebarPosition::Left);
    keys(&mut state, " e");
    select(&mut state, "docs");
    keys(&mut state, "dd");
    keys(&mut state, ":w\n");
    assert!(root.join("docs").is_dir(), "waits for confirmation");
    keys(&mut state, "y");
    assert!(!root.join("docs").exists());
    assert!(!names(&mut state).contains(&"docs".to_string()));
}

#[test]
fn deleting_an_open_directory_takes_its_contents() {
    let _lock = lock();
    let directory = project();
    let root = fs::canonicalize(directory.path()).unwrap();
    let mut state = sidebar_state(directory.path(), "README.md", SidebarPosition::Left);
    keys(&mut state, " e");
    select(&mut state, "src");
    keys(&mut state, "\n");
    keys(&mut state, "dd");
    // Its contents are not left behind for `docs/` to take in.
    assert_eq!(state.sidebar_text_for_test(), "docs/\n.env\nREADME.md");
    keys(&mut state, ":w\n");
    let prompt = state.status_msg.clone().unwrap_or_default();
    assert!(prompt.contains("src/main.rs"), "{prompt}");
    assert!(!prompt.contains("docs/"), "{prompt}");
    keys(&mut state, "y");
    assert!(!root.join("src").exists());
    assert!(root.join("docs").is_dir());
    assert!(fs::read_dir(root.join("docs")).unwrap().next().is_none());
}

#[test]
fn put_lines_move_directories_with_their_contents() {
    let _lock = lock();
    let directory = project();
    let root = fs::canonicalize(directory.path()).unwrap();
    let mut state = sidebar_state(directory.path(), "README.md", SidebarPosition::Left);
    keys(&mut state, " e");
    select(&mut state, "src");
    keys(&mut state, "\ndd");
    select(&mut state, "docs");
    // `p` below a closed directory sits beside it; `>>` then nests all of it.
    keys(&mut state, "p");
    assert_eq!(
        state.sidebar_text_for_test(),
        "docs/\nsrc/\n  app/\n  main.rs\n.env\nREADME.md"
    );
    keys(&mut state, ">>");
    assert_eq!(
        state.sidebar_text_for_test(),
        "docs/\n  src/\n    app/\n    main.rs\n.env\nREADME.md"
    );
    // Each step undoes whole.
    keys(&mut state, "u");
    assert_eq!(
        state.sidebar_text_for_test(),
        "docs/\nsrc/\n  app/\n  main.rs\n.env\nREADME.md"
    );
    keys(&mut state, ">>:w\n");
    assert_eq!(
        fs::read_to_string(root.join("docs/src/main.rs")).unwrap(),
        "fn main() {}\n"
    );
    assert!(root.join("docs/src/app/mod.rs").is_file());
    assert!(!root.join("src").exists());
}

#[test]
fn yanked_lines_put_elsewhere_copy_their_entries() {
    let _lock = lock();
    let directory = project();
    let root = fs::canonicalize(directory.path()).unwrap();
    let mut state = sidebar_state(directory.path(), "README.md", SidebarPosition::Left);
    keys(&mut state, " e");
    select(&mut state, "src");
    keys(&mut state, "\n");
    // A file put inside `src/` and renamed copies README.md under the new name.
    select(&mut state, "README.md");
    keys(&mut state, "yy");
    select(&mut state, "main.rs");
    keys(&mut state, "pciwGUIDE\x1b");
    // A directory put beside itself under another name copies all of it.
    select(&mut state, "src");
    keys(&mut state, "yy");
    select(&mut state, "README.md");
    keys(&mut state, "pcwlib\x1b");
    assert_eq!(
        state.sidebar_text_for_test(),
        "docs/\nsrc/\n  app/\n  main.rs\n  GUIDE.md\n.env\nREADME.md\nlib/\n  app/\n  main.rs\n  GUIDE.md"
    );
    keys(&mut state, ":w\n");
    let status = state.status_msg.clone().unwrap_or_default();
    assert!(status.contains("copied"), "{status}");
    assert_eq!(
        fs::read_to_string(root.join("src/GUIDE.md")).unwrap(),
        "# Project\nsecond line\n"
    );
    assert_eq!(
        fs::read_to_string(root.join("lib/app/mod.rs")).unwrap(),
        "pub mod state;\n"
    );
    assert_eq!(
        fs::read_to_string(root.join("lib/GUIDE.md")).unwrap(),
        "# Project\nsecond line\n"
    );
    assert!(root.join("README.md").is_file());
    assert!(root.join("src/main.rs").is_file());
}

#[test]
fn cutting_and_putting_twice_copies_and_removes_the_original() {
    let _lock = lock();
    let directory = project();
    let root = fs::canonicalize(directory.path()).unwrap();
    let mut state = sidebar_state(directory.path(), "README.md", SidebarPosition::Left);
    keys(&mut state, " e");
    select(&mut state, "src");
    keys(&mut state, "\n");
    select(&mut state, "README.md");
    keys(&mut state, "dd");
    select(&mut state, "main.rs");
    keys(&mut state, "p");
    select(&mut state, "docs");
    keys(&mut state, "p:w\ny");
    for copy in ["src/README.md", "README.md"] {
        assert_eq!(
            fs::read_to_string(root.join(copy)).unwrap(),
            "# Project\nsecond line\n",
            "{copy}"
        );
    }
}

#[test]
fn moving_lines_carries_entries_into_and_out_of_directories() {
    let _lock = lock();
    let directory = project();
    let root = fs::canonicalize(directory.path()).unwrap();
    let mut state = sidebar_state(directory.path(), "README.md", SidebarPosition::Left);
    keys(&mut state, " e");
    select(&mut state, "src");
    keys(&mut state, "\n");
    // `K` takes `.env` up past `main.rs`, into `src/`.
    select(&mut state, ".env");
    keys(&mut state, "VK\x1b");
    assert_eq!(
        state.sidebar_text_for_test(),
        "docs/\nsrc/\n  app/\n  .env\n  main.rs\nREADME.md"
    );
    // `J` takes `src/` and everything in it down past `README.md`.
    select(&mut state, "src");
    keys(&mut state, "VJ");
    assert_eq!(
        state.sidebar_text_for_test(),
        "docs/\nREADME.md\nsrc/\n  app/\n  .env\n  main.rs"
    );
    assert_eq!(
        state.sidebar_selected_name_for_test().as_deref(),
        Some("src")
    );
    keys(&mut state, "\x1bu");
    assert_eq!(
        state.sidebar_text_for_test(),
        "docs/\nsrc/\n  app/\n  .env\n  main.rs\nREADME.md"
    );
    keys(&mut state, ":w\n");
    assert_eq!(
        fs::read_to_string(root.join("src/.env")).unwrap(),
        "KEY=value\n"
    );
    assert!(!root.join(".env").exists());
}

#[test]
fn hidden_files_toggle_and_escape_returns_to_the_editor() {
    let _lock = lock();
    let directory = project();
    fs::create_dir(directory.path().join(".git")).unwrap();
    let mut state = sidebar_state(directory.path(), "README.md", SidebarPosition::Left);
    keys(&mut state, " e");
    // Hidden folders, `.git` included, follow the toggle like hidden files.
    for hidden in [".env", ".git"] {
        assert!(names(&mut state).contains(&hidden.to_string()), "{hidden}");
    }
    keys(&mut state, "g.");
    for hidden in [".env", ".git"] {
        assert!(!names(&mut state).contains(&hidden.to_string()), "{hidden}");
    }
    keys(&mut state, "\x1b");
    assert!(state.sidebar_is_visible());
    assert!(!state.sidebar_is_focused());
    assert_eq!(active_file_name(&state), "README.md");
    keys(&mut state, " e");
    keys(&mut state, ":q\n");
    assert!(!state.sidebar_is_visible());
    assert_eq!(active_file_name(&state), "README.md");
}

#[test]
fn right_sidebar_draws_over_the_code() {
    let _lock = lock();
    let directory = project();
    let mut state = sidebar_state(directory.path(), "README.md", SidebarPosition::Right);
    keys(&mut state, " e");
    let window = draw(&mut state, 80, 12);
    // The editor keeps the full width; the sidebar covers its right side.
    assert!(cells(&window, 1, 0, 56).contains("# Project"));
    for row in 0..11 {
        assert_eq!(cells(&window, row, 57, 58), "▏", "row {row}");
    }
    assert!(
        cells(&window, 0, 58, 80).trim_start().starts_with('~')
            || cells(&window, 0, 58, 80).contains(
                fs::canonicalize(directory.path())
                    .unwrap()
                    .file_name()
                    .unwrap()
                    .to_str()
                    .unwrap()
            )
    );
    assert!(cells(&window, 0, 0, 56).contains("README.md"));
    assert!(cells(&window, 2, 56, 80).contains("src/"));
    assert!(cells(&window, 11, 0, 10).contains("NORMAL"));

    // Moving toward the editor unfocuses; toward the sidebar focuses again.
    state.focus_split(crate::app::state::SplitDirection::Left);
    assert!(!state.sidebar_is_focused());
    state.focus_split(crate::app::state::SplitDirection::Right);
    assert!(state.sidebar_is_focused());
    keys(&mut state, "\x1b");

    // Popups stay above the tree.
    keys(&mut state, ":");
    let window = draw(&mut state, 80, 12);
    let popup_rows: Vec<String> = (0..11).map(|row| window.row_text(row)).collect();
    assert!(
        popup_rows
            .iter()
            .any(|row| row.contains('│') || row.contains('╭')),
        "{popup_rows:#?}"
    );
}

#[test]
fn zen_shows_the_tree_over_the_code_only_while_it_has_focus() {
    use crate::app::state::SplitDirection;
    let _lock = lock();
    let directory = project();
    let wide = "0123456789".repeat(6);
    fs::write(directory.path().join("wide.txt"), format!("{wide}\n")).unwrap();
    let mut state = sidebar_state(directory.path(), "wide.txt", SidebarPosition::Left);
    state.zen.enabled = true;
    state.zen.width_percent = 60;
    state.zen.min_width = 1;
    // The zen area is columns 20 to 80; the open tree stays hidden until focused.
    keys(&mut state, " e\x1b");
    assert!(state.sidebar_is_visible());
    assert_eq!(state.sidebar_width(60), 0);
    let before = draw(&mut state, 100, 12);
    let text_x = before.row_text(0).find("0123").expect("code");
    assert_eq!(before.cursor.expect("editor cursor").x as usize, text_x);

    // Focused, it covers the left of the zen area and the code keeps its columns.
    keys(&mut state, " e");
    assert!(state.sidebar_is_focused());
    let open = draw(&mut state, 100, 12);
    for row in 0..11 {
        assert_eq!(cells(&open, row, 42, 43), "▕", "row {row}");
    }
    assert!(
        cells(&open, 2, 20, 42).contains("src/"),
        "{}",
        open.row_text(2)
    );
    assert_eq!(cells(&open, 0, 44, 80), cells(&before, 0, 44, 80));
    assert_ne!(cells(&open, 11, 42, 43), "▕");
    // The cursor is in the tree rather than lost behind it.
    let cursor = open.cursor.expect("tree cursor");
    assert!(cursor.visible && (20..42).contains(&cursor.x), "{cursor:?}");

    // Back in the editor, the tree hides and the code is as it was.
    keys(&mut state, "\x1b");
    assert!(state.sidebar_is_visible() && !state.sidebar_is_focused());
    let hidden = draw(&mut state, 100, 12);
    assert_eq!(hidden.row_text(0), before.row_text(0));
    assert_eq!(hidden.cursor.expect("editor cursor").x as usize, text_x);

    // Moving toward the tree shows it; opening a file from it hides it again.
    state.focus_split(SplitDirection::Left);
    assert!(state.sidebar_is_focused());
    assert_eq!(cells(&draw(&mut state, 100, 12), 3, 42, 43), "▕");
    select(&mut state, "README.md");
    keys(&mut state, "\n");
    assert_eq!(active_file_name(&state), "README.md");
    assert!(!state.sidebar_is_focused());
    assert_ne!(cells(&draw(&mut state, 100, 12), 3, 42, 43), "▕");

    // Leaving zen with the tree focused docks it beside the editor again.
    state.focus_split(SplitDirection::Left);
    state.toggle_zen();
    let standard = draw(&mut state, 100, 12);
    assert_eq!(cells(&standard, 3, 22, 23), "▕");
    assert!(standard.row_text(1).contains("# Project"));
}

#[test]
fn mouse_opens_tree_files_switches_tabs_and_keeps_editor_clicks_aligned() {
    let _lock = lock();
    let directory = project();
    let mut state = sidebar_state(directory.path(), "README.md", SidebarPosition::Left);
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

#[test]
fn visual_selection_covers_whole_rows_and_icons() {
    let _lock = lock();
    let directory = project();
    let mut state = sidebar_state(directory.path(), "README.md", SidebarPosition::Left);
    keys(&mut state, " e");
    let selection = Some(UiStyle::default().theme.selection_bg);
    select(&mut state, "src");
    keys(&mut state, "Vj");
    let window = draw(&mut state, 80, 12);
    // Rows 2 and 3 (`src/` and `.env`) are selected edge to edge, icons included.
    for row in [2, 3] {
        for x in 0..22 {
            assert_eq!(window.backgrounds[row][x], selection, "row {row} x {x}");
        }
    }
    assert_ne!(window.backgrounds[4][5], selection);

    // A characterwise selection from a name's first letter takes its icon too.
    keys(&mut state, "\x1b");
    select(&mut state, "docs");
    keys(&mut state, "0vl");
    let window = draw(&mut state, 80, 12);
    let row: usize = 1;
    let icon = cells(&window, row as u16, 0, 22)
        .chars()
        .position(|character| character == '▸')
        .unwrap();
    assert_eq!(window.backgrounds[row][icon], selection);
    assert_eq!(window.backgrounds[row][icon + 3], selection, "o of docs");
    assert_ne!(window.backgrounds[row][icon + 4], selection, "c of docs");
    assert_ne!(window.backgrounds[row][0], selection);
}

#[test]
fn switching_files_marks_the_tree_without_scrolling_it() {
    let _lock = lock();
    let directory = project();
    let root = fs::canonicalize(directory.path()).unwrap();
    for index in 0..20 {
        fs::write(root.join(format!("z_{index:02}.txt")), "").unwrap();
    }
    let mut state = sidebar_state(directory.path(), "README.md", SidebarPosition::Left);
    keys(&mut state, " e");
    keys(&mut state, "gg");
    draw(&mut state, 80, 12);
    assert_eq!(state.sidebar_scroll_offset(), 0);
    keys(&mut state, "\x1b");
    keys(
        &mut state,
        &format!(":e {}\n", root.join("z_19.txt").display()),
    );
    draw(&mut state, 80, 12);
    assert_eq!(state.sidebar_scroll_offset(), 0, "the tree stays put");
    assert_eq!(
        state.sidebar_selected_name_for_test().as_deref(),
        Some("z_19.txt")
    );
    // Focusing the tree brings the marked file into view.
    keys(&mut state, " e");
    draw(&mut state, 80, 12);
    assert!(state.sidebar_scroll_offset() > 0);
}

#[test]
fn gutter_signs_take_the_gap_beside_the_edge() {
    let _lock = lock();
    let directory = project();
    let mut state = sidebar_state(directory.path(), "README.md", SidebarPosition::Left);
    state.configure_mouse(true, false, false, 3, 3);
    keys(&mut state, " e\x1b");
    let plain = draw(&mut state, 80, 12);
    let code_x = cells(&plain, 1, 0, 80).find('#').unwrap();
    assert_eq!(cells(&plain, 1, 22, 24), "▕ ");

    // A mark shares the git sign column, which then sits against the edge
    // and leaves the code where it was.
    keys(&mut state, "ma");
    let window = draw(&mut state, 80, 12);
    assert_eq!(cells(&window, 1, 22, 24), "▕a", "{}", window.row_text(1));
    assert_eq!(cells(&window, 1, 0, 80).find('#').unwrap(), code_x);
    // The tab bar keeps its place beside the edge.
    assert_eq!(cells(&window, 0, 22, 24), cells(&plain, 0, 22, 24));

    // The sign column belongs to the editor, so it no longer grabs the border.
    drag_border(&mut state, 23, 30);
    assert_eq!(state.sidebar_width(80), 24);
    // The edge still does.
    drag_border(&mut state, 22, 26);
    assert_eq!(state.sidebar_width(80), 28);
}

fn drag_border(state: &mut EditorState, from: u16, to: u16) {
    let mut clipboard = None;
    let button = MouseButton::Left;
    for event in [
        Event::MouseClick {
            x: from,
            y: 3,
            button,
        },
        Event::MouseDrag {
            x: to,
            y: 3,
            button,
        },
        Event::MouseRelease {
            x: to,
            y: 3,
            button,
        },
    ] {
        handle_editor_event(state, &mut clipboard, event);
    }
}

#[test]
fn toggling_keeps_the_tree_where_it_was_and_zz_centres_it() {
    let _lock = lock();
    let directory = project();
    for index in 0..30 {
        fs::write(directory.path().join(format!("z_{index:02}.txt")), "").unwrap();
    }
    let mut state = sidebar_state(directory.path(), "README.md", SidebarPosition::Left);
    keys(&mut state, " e");
    draw(&mut state, 80, 12);
    select(&mut state, "z_20.txt");
    draw(&mut state, 80, 12);
    let line = state
        .sidebar_rows_for_test()
        .iter()
        .position(|(_, name, _)| name == "z_20.txt")
        .unwrap();
    // `zz` puts the cursor line in the middle of the tree's rows.
    keys(&mut state, "zz");
    let rows = 12 - 1 - 1; // The header, beside the tab bar, and the status line.
    draw(&mut state, 80, 12);
    assert_eq!(state.sidebar_scroll_offset(), line - rows / 2);
    // `zt` puts it at the top, keeping the usual two rows of context.
    keys(&mut state, "zt");
    draw(&mut state, 80, 12);
    assert_eq!(state.sidebar_scroll_offset(), line - 2);
    keys(&mut state, "zz");
    draw(&mut state, 80, 12);
    let scroll = state.sidebar_scroll_offset();

    // Closing and reopening comes back to the same entry and scroll.
    keys(&mut state, " e");
    assert!(!state.sidebar_is_visible());
    keys(&mut state, " e");
    draw(&mut state, 80, 12);
    assert_eq!(
        state.sidebar_selected_name_for_test().as_deref(),
        Some("z_20.txt")
    );
    assert_eq!(state.sidebar_scroll_offset(), scroll);
}

#[test]
fn dragging_the_border_past_the_minimum_closes_the_sidebar() {
    let _lock = lock();
    let directory = project();
    let mut fresh = sidebar_state(directory.path(), "README.md", SidebarPosition::Left);
    fresh.configure_explorer(ExplorerConfig {
        style: ExplorerLayout::Sidebar,
        sidebar_width: 40,
        ..ExplorerConfig::default()
    });
    let mut state = sidebar_state(directory.path(), "README.md", SidebarPosition::Left);
    state.configure_explorer(ExplorerConfig {
        style: ExplorerLayout::Sidebar,
        sidebar_width: 40,
        ..ExplorerConfig::default()
    });
    state.resize_sidebar(24);
    state.configure_mouse(true, false, false, 3, 3);
    keys(&mut state, " e\x1b");
    draw(&mut state, 80, 12);
    drag_border(&mut state, 22, 3);
    assert!(!state.sidebar_is_visible());
    // Reopening fits the rows again instead of the dragged width.
    keys(&mut state, " e");
    let mut fresh_clipboard = None;
    handle_editor_event(&mut fresh, &mut fresh_clipboard, Event::Character(' '));
    handle_editor_event(&mut fresh, &mut fresh_clipboard, Event::Character('e'));
    assert!(state.sidebar_is_visible());
    assert_eq!(state.sidebar_width(80), fresh.sidebar_width(80));
    assert_ne!(state.sidebar_width(80), 24);

    // Dragging back out in the same drag reopens it at that width.
    draw(&mut state, 80, 12);
    let edge = state.sidebar_width(80) - 2;
    let mut clipboard = None;
    let button = MouseButton::Left;
    for event in [
        Event::MouseClick {
            x: edge,
            y: 3,
            button,
        },
        Event::MouseDrag { x: 3, y: 3, button },
        Event::MouseDrag {
            x: 20,
            y: 3,
            button,
        },
        Event::MouseRelease {
            x: 20,
            y: 3,
            button,
        },
    ] {
        handle_editor_event(&mut state, &mut clipboard, event);
    }
    assert!(state.sidebar_is_visible());
    assert_eq!(state.sidebar_width(80), 22);
}

#[test]
fn without_icons_file_names_sit_right_after_their_guides() {
    let _lock = lock();
    let directory = project();
    let mut state = sidebar_state(directory.path(), "README.md", SidebarPosition::Left);
    keys(&mut state, " e");
    select(&mut state, "src");
    keys(&mut state, "\n");
    let window = draw(&mut state, 80, 12);
    let rows: Vec<String> = (0..12).map(|row| cells(&window, row, 1, 22)).collect();
    let row = |name: &str| {
        rows.iter()
            .find(|row| row.contains(name))
            .unwrap_or_else(|| panic!("{name} in {rows:?}"))
            .trim_end()
            .to_string()
    };
    assert_eq!(row("src/"), "▾ src/");
    assert_eq!(row("app/"), "│ ▸ app/");
    assert_eq!(row("main.rs"), "└ main.rs");
    assert_eq!(row("README.md"), "README.md");
}

#[test]
fn sidebar_hugs_its_rows_until_resized() {
    let _lock = lock();
    let directory = project();
    let root = fs::canonicalize(directory.path()).unwrap();
    fs::write(root.join("a_rather_long_file_name.txt"), "").unwrap();
    let mut state =
        EditorState::new(EditorSession::open_initial_file(root.join("README.md")).unwrap());
    state.configure_explorer(ExplorerConfig {
        style: ExplorerLayout::Sidebar,
        sidebar_width: 40,
        ..ExplorerConfig::default()
    });
    state.set_sidebar_root_for_test(root.clone());
    keys(&mut state, " e");
    // A space, the name (a file has no icon cells without icons), then the
    // edge and the gap.
    let name = "a_rather_long_file_name.txt".len() as u16;
    let title = root.file_name().unwrap().len() as u16;
    let fit = 1 + name.max(title) + 2;
    assert_eq!(state.sidebar_width(120), fit);
    let window = draw(&mut state, 120, 12);
    let row = (0..12)
        .find(|row| {
            window
                .row_text(*row)
                .contains("a_rather_long_file_name.txt")
        })
        .unwrap();
    assert_eq!(
        cells(&window, row, fit as usize - 3, fit as usize - 1),
        "t▕",
        "{}",
        window.row_text(row)
    );

    // Reopening keeps the width it first fitted.
    keys(&mut state, "\x1b:sidebar\n:sidebar\n");
    assert!(state.sidebar_is_visible());
    assert_eq!(state.sidebar_width(120), fit);
    // `sidebar_width` caps the fit, and lifting the cap restores it.
    state.configure_explorer(ExplorerConfig {
        style: ExplorerLayout::Sidebar,
        sidebar_width: 20,
        ..ExplorerConfig::default()
    });
    assert_eq!(state.sidebar_width(120), 20);
    state.configure_explorer(ExplorerConfig {
        style: ExplorerLayout::Sidebar,
        sidebar_width: 40,
        ..ExplorerConfig::default()
    });
    assert_eq!(state.sidebar_width(120), fit);

    // A dragged width sticks.
    state.resize_sidebar(33);
    keys(&mut state, ":sidebar\n:sidebar\n");
    assert_eq!(state.sidebar_width(120), 33);
}
