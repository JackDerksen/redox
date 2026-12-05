//! The todo list: a project-wide search for todo comments, opened with `<leader>t`.

use std::fs;
use std::time::{Duration, Instant};

use redox_core::{EditorSession, Pos};

use super::support::{active_file_name, draw, keys, lock};
use crate::app::{EditorMode, EditorState};
use crate::project::Project;
use crate::todo::TodoKind;

fn project() -> tempfile::TempDir {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    fs::create_dir_all(root.join("src")).unwrap();
    fs::create_dir_all(root.join("target")).unwrap();
    fs::write(
        root.join("src/main.rs"),
        "fn main() {\n    // TODO: wire it up\n    let s = \"FIX: not a comment\";\n}\n",
    )
    .unwrap();
    fs::write(root.join("src/lib.py"), "x = 1  # HACK(jack): temporary\n").unwrap();
    fs::write(root.join("notes.txt"), "TODO: prose is not a comment\n").unwrap();
    fs::write(root.join("target/build.rs"), "// FIXME: ignored by git\n").unwrap();
    fs::write(root.join(".gitignore"), "target/\n").unwrap();
    directory
}

fn wait_for_scan(state: &mut EditorState) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while state.todo_popup().is_some_and(|popup| popup.scanning) {
        assert!(Instant::now() < deadline, "the todo scan did not finish");
        state.poll_todo_scan();
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn leader_t_lists_comment_todos_in_the_project_and_opens_them() {
    let _guard = lock();
    let directory = project();
    let root = fs::canonicalize(directory.path()).unwrap();
    let mut state =
        EditorState::new(EditorSession::open_initial_file(root.join("src/lib.py")).unwrap());
    state.attach_project(Project::in_tree(root.clone()));

    keys(&mut state, " t");
    assert_eq!(state.mode, EditorMode::TodoList);
    wait_for_scan(&mut state);
    let found = state
        .todo_items_for_test()
        .into_iter()
        .map(|item| (item.label, item.line, item.kind, item.message))
        .collect::<Vec<_>>();
    assert_eq!(
        found,
        vec![
            ("src/lib.py".into(), 0, TodoKind::Hack, "temporary".into()),
            ("src/main.rs".into(), 1, TodoKind::Todo, "wire it up".into()),
        ]
    );

    let window = draw(&mut state, 160, 40);
    let text = (0..40).map(|row| window.row_text(row)).collect::<Vec<_>>();
    assert!(text.iter().any(|row| row.contains(" HACK  temporary")));
    assert!(text.iter().any(|row| row.contains(" TODO  wire it up")));
    assert!(text.iter().any(|row| row.contains("2/2")));

    // Filtering narrows the list; Enter opens the todo at its keyword.
    keys(&mut state, "wire\n");
    assert_eq!(state.mode, EditorMode::Normal);
    assert_eq!(active_file_name(&state), "main.rs");
    assert_eq!(state.active_cursor_pos(), Pos::new(1, 7));

    // `:todos` reopens it, Escape closes it.
    keys(&mut state, ":todos\n");
    assert_eq!(state.mode, EditorMode::TodoList);
    keys(&mut state, "\x1b");
    assert_eq!(state.mode, EditorMode::Normal);
}

#[test]
fn unsaved_edits_are_searched_as_they_are() {
    let _guard = lock();
    let directory = project();
    let root = fs::canonicalize(directory.path()).unwrap();
    let mut state =
        EditorState::new(EditorSession::open_initial_file(root.join("src/lib.py")).unwrap());
    state.attach_project(Project::in_tree(root));
    keys(&mut state, "O# NOTE: not saved yet\x1b");

    keys(&mut state, " t");
    wait_for_scan(&mut state);
    let found = state
        .todo_items_for_test()
        .into_iter()
        .filter(|item| item.label == "src/lib.py")
        .map(|item| (item.line, item.kind))
        .collect::<Vec<_>>();
    assert_eq!(found, vec![(0, TodoKind::Note), (1, TodoKind::Hack)]);
}
