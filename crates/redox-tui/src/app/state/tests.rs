use super::*;
use crate::ui::text_style::TextStyle;
use redox_core::{
    BufferLoadPhase, DelimiterKind, TextObjectKind, TextObjectScope, TextObjectSpec,
    VisualModeKind, motion::Motion,
};
use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::panic::{self, UnwindSafe};
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::input::{InputAction, InsertKind, OperatorTarget, TextObjectOperator};
use crate::ui::STATUS_BAR_HEIGHT_ROWS;
use crate::ui::syntax::SyntaxLanguage;

fn temp_file_path(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock went backwards")
        .as_nanos();
    std::env::temp_dir().join(format!("redox_state_test_{tag}_{nanos}.txt"))
}

/// Opens an editor on a temporary `.txt` file holding `text`. The file is removed when the
/// returned path drops, including when the test panics.
fn scratch_state(text: &str) -> (EditorState, tempfile::TempPath) {
    let path = tempfile::Builder::new()
        .prefix("redox_state_test_")
        .suffix(".txt")
        .tempfile()
        .expect("failed to create test file")
        .into_temp_path();
    (state_with_text(path.to_path_buf(), text), path)
}

fn state_with_text(path: PathBuf, text: &str) -> EditorState {
    fs::write(&path, text).expect("failed to write test file");
    let session = EditorSession::open_initial_file(&path).expect("failed to open session");
    EditorState::new(session)
}

fn undo_history_of(state: &EditorState, buffer_id: BufferId) -> &UndoHistory {
    &state
        .views
        .get(&buffer_id)
        .expect("missing view")
        .undo_history
}

fn apply_keys(state: &mut EditorState, keys: &str) {
    use minui::prelude::input::Event;

    for character in keys.chars() {
        let event = match character {
            '\u{1b}' => Event::Escape,
            '\u{8}' => Event::Backspace,
            '\r' => Event::Enter,
            character => Event::Character(character),
        };
        let action = crate::input::map_event_with_state(&mut state.input, state.mode, &event);
        if !matches!(
            action,
            InputAction::ToggleMacroRecording | InputAction::StartMacroRecording { .. }
        ) {
            state.record_macro_key(&crate::input::macro_key_label(&event));
        }
        state.apply_input(action, 80, 24);
    }
}

#[test]
fn calculator_commands_preview_insert_and_cancel_without_changing_registers() {
    let original = "ab猫cd\n";
    let (mut state, _path) = scratch_state(original);
    state
        .views
        .entry(state.session.active_id())
        .or_default()
        .cursor
        .cursor = Pos::new(0, 2);
    state.private_register = "keep".to_string();
    enter_command_mode(&mut state);
    apply_keys(&mut state, "5+(2*3)");
    assert_eq!(
        state.command_calculation_preview().as_deref(),
        Some(" = 11")
    );
    assert_eq!(state.session.active_buffer().to_string(), original);
    state.apply_input(InputAction::CommandMoveLeft, 80, 24);
    assert_eq!(
        state.command_calculation_preview().as_deref(),
        Some(" = 11")
    );
    state.apply_input(InputAction::CommandComplete, 80, 24);
    assert_eq!(state.command_line, "5+(2*3)");
    state.apply_input(InputAction::CommandEnter, 80, 24);
    assert_eq!(state.mode, EditorMode::Normal);
    assert_eq!(state.session.active_buffer().to_string(), "ab11猫cd\n");
    assert_eq!(state.private_register, "keep");
    state.apply_input(InputAction::Undo, 80, 24);
    assert_eq!(state.session.active_buffer().to_string(), original);
    state.apply_input(InputAction::Redo, 80, 24);
    assert_eq!(state.session.active_buffer().to_string(), "ab11猫cd\n");
    state.apply_input(InputAction::RepeatLastChange { count: None }, 80, 24);
    assert_eq!(state.session.active_buffer().to_string(), "ab1111猫cd\n");
    state.apply_input(InputAction::Undo, 80, 24);

    enter_command_mode(&mut state);
    apply_keys(&mut state, "5+(2x3)");
    assert_eq!(
        state.command_calculation_preview().as_deref(),
        Some(" = 11")
    );
    state.apply_input(InputAction::CommandCancel, 80, 24);
    assert_eq!(state.mode, EditorMode::Normal);
    assert_eq!(state.session.active_buffer().to_string(), "ab11猫cd\n");
    assert_eq!(state.status_msg, None);

    enter_command_mode(&mut state);
    apply_keys(&mut state, "1/0");
    assert_eq!(state.command_calculation_preview(), None);
    state.apply_input(InputAction::CommandEnter, 80, 24);
    assert_eq!(state.mode, EditorMode::Command);
    assert_eq!(state.command_line, "1/0");
    assert_eq!(
        state.status_msg.as_deref(),
        Some("calculator: division by zero")
    );
    assert_eq!(state.session.active_buffer().to_string(), "ab11猫cd\n");
    state.apply_input(InputAction::CommandCancel, 80, 24);
    assert_eq!(state.private_register, "keep");

    for (command, result) in [
        ("100 binary to decimal", "4"),
        ("e hex to decimal", "14"),
        ("100 km/h to mph", "62.1371192237334"),
        ("1 mebibyte to kibibytes", "1024"),
        ("90 minutes to seconds", "5400"),
        ("FF8000 hex to rgb", "rgb(255, 128, 0)"),
    ] {
        let command = format!("convert {command}");
        let before = state.session.active_buffer().to_string();
        let cursor = state.active_cursor_pos();
        enter_command_mode(&mut state);
        apply_keys(&mut state, &command);
        assert_eq!(
            state.command_calculation_preview(),
            Some(format!(": {result}"))
        );
        state.apply_input(InputAction::CommandCancel, 80, 24);
        assert_eq!(state.session.active_buffer().to_string(), before);
        enter_command_mode(&mut state);
        apply_keys(&mut state, &command);
        state.apply_input(InputAction::CommandEnter, 80, 24);
        let mut expected = before.clone();
        let byte = before
            .char_indices()
            .nth(cursor.col)
            .expect("cursor within line")
            .0;
        expected.insert_str(byte, result);
        assert_eq!(state.session.active_buffer().to_string(), expected);
        assert_eq!(state.private_register, "keep");
        state.apply_input(InputAction::Undo, 80, 24);
        assert_eq!(state.session.active_buffer().to_string(), before);
    }
    for command in ["e 16 to 10", "ex 36 to 10"] {
        enter_command_mode(&mut state);
        apply_keys(&mut state, command);
        assert_eq!(state.command_calculation_preview(), None);
        state.apply_input(InputAction::CommandCancel, 80, 24);
    }
}

#[test]
fn replay_dot_preserves_insert_sessions_and_count_override() {
    let (mut state, path) = scratch_state("one two three\n");

    apply_keys(&mut state, "cwnew\u{1b}");
    assert_eq!(state.session.active_buffer().to_string(), "new two three\n");
    assert_eq!(state.mode, EditorMode::Normal);
    apply_keys(&mut state, "w.");
    assert_eq!(state.session.active_buffer().to_string(), "new new three\n");
    assert_eq!(state.mode, EditorMode::Normal);
    apply_keys(&mut state, "u");
    assert_eq!(state.session.active_buffer().to_string(), "new two three\n");

    let mut state = state_with_text(path.to_path_buf(), "one\ntwo\nthree\nfour\nfive\nsix\n");
    apply_keys(&mut state, "2dd");
    assert_eq!(
        state.session.active_buffer().to_string(),
        "three\nfour\nfive\nsix\n"
    );
    apply_keys(&mut state, "3.");
    assert_eq!(state.session.active_buffer().to_string(), "six\n");
    apply_keys(&mut state, "u");
    assert_eq!(
        state.session.active_buffer().to_string(),
        "three\nfour\nfive\nsix\n"
    );

    let mut state = state_with_text(path.to_path_buf(), "\n");
    apply_keys(&mut state, "iab\u{1b}A\u{1b}03.");
    assert_eq!(state.session.active_buffer().to_string(), "abababab\n");
    apply_keys(&mut state, "u.");
    assert_eq!(state.session.active_buffer().to_string(), "abababab\n");
}

#[test]
fn replay_counted_macros_undo_as_one_edit_and_list_session_registers() {
    let path = temp_file_path("counted_macro_undo");
    for recording in ["QaxQ", "Qaix\u{1b}lQ", "QaxuxQ", "QaxQQb@a@aQ"] {
        let mut state = state_with_text(path.clone(), "abcdefghijklmnop\n");
        apply_keys(&mut state, recording);
        let register = if recording.contains("Qb") { 'b' } else { 'a' };
        let before = state.session.active_buffer().to_string();
        let cursor = state.active_cursor_pos();
        apply_keys(&mut state, &format!("3@{register}"));
        let after = state.session.active_buffer().to_string();
        assert_ne!(after, before, "{recording}");
        apply_keys(&mut state, "u");
        assert_eq!(
            state.session.active_buffer().to_string(),
            before,
            "{recording}"
        );
        assert_eq!(state.active_cursor_pos(), cursor, "{recording}");
        state.apply_input(InputAction::Redo, 80, 24);
        assert_eq!(
            state.session.active_buffer().to_string(),
            after,
            "{recording}"
        );
    }

    let mut state = state_with_text(path.clone(), "abcdefghij\n");
    apply_keys(&mut state, "QaxQ@a@a@auuu");
    let before = state.session.active_buffer().to_string();
    apply_keys(&mut state, "3@au");
    assert_eq!(state.session.active_buffer().to_string(), before);

    let mut state = state_with_text(path.clone(), "abcdefghij\n");
    run_command(&mut state, "macros");
    assert_eq!(
        state.status_msg.as_deref(),
        Some("no macros recorded in this session")
    );
    apply_keys(&mut state, "Q3xQQ!xQ");
    let before = state.session.active_buffer().to_string();
    apply_keys(&mut state, "3@3u@!");
    assert_eq!(state.session.active_buffer().to_string(), before[1..]);
    run_command(&mut state, "macros");
    assert_eq!(
        state.status_msg.as_deref(),
        Some("Session macros:\n@!  x\n@3  x")
    );
    enter_command_mode(&mut state);
    apply_keys(&mut state, "mac");
    assert_eq!(state.command_completion_suffix(), Some("ros"));
    let _ = fs::remove_file(path);
}

#[test]
fn replay_macros_handle_undo_recursion_and_insert_pane_changes() {
    let (mut state, _path) = scratch_state("abc\n");
    apply_keys(&mut state, "iZ\u{1b}QaxuQ@a");
    assert_eq!(state.session.active_buffer().to_string(), "Zabc\n");
    apply_keys(&mut state, "Qb@zQ@b");
    assert_eq!(state.status_msg.as_deref(), Some("macro @z is empty"));
    apply_keys(&mut state, "Qc@cQ@c");
    assert_eq!(
        state.status_msg.as_deref(),
        Some("playback stopped: replay limit reached")
    );
    assert_eq!(state.session.active_buffer().to_string(), "Zabc\n");

    state.set_editor_area_size(80, 23);
    let original_id = state.session.active_id();
    state.split_active_pane(SplitAxis::Vertical);
    let second_id = state.session.open_unnamed_buffer();
    apply_keys(&mut state, "ix");
    state.apply_input(InputAction::SplitFocusLeft, 80, 24);
    apply_keys(&mut state, "y\u{1b}.");
    assert_eq!(state.session.active_id(), original_id);
    assert_eq!(state.session.buffer(second_id).unwrap().to_string(), "x");
    assert_eq!(state.session.active_buffer().to_string(), "yyZabc\n");
}

#[test]
fn replay_dot_restores_visual_wrap_extent() {
    let (mut state, _path) = scratch_state("one two\nabc xyz\n");

    apply_keys(&mut state, "v2l [");
    assert_eq!(
        state.session.active_buffer().to_string(),
        "[one] two\nabc xyz\n"
    );
    apply_keys(&mut state, "j0.");
    assert_eq!(
        state.session.active_buffer().to_string(),
        "[one] two\n[abc] xyz\n"
    );
    assert_eq!(state.mode, EditorMode::Normal);
    assert!(state.active_visual_selection().is_none());
    apply_keys(&mut state, "u");
    assert_eq!(
        state.session.active_buffer().to_string(),
        "[one] two\nabc xyz\n"
    );
}

#[test]
fn replay_macros_record_calls_once_and_append_registers() {
    let (mut state, _path) = scratch_state("abcdefghij\n");

    apply_keys(&mut state, "Qa");
    assert_eq!(state.recording_macro_register(), Some("a"));
    apply_keys(&mut state, "xQ");
    assert_eq!(state.recording_macro_register(), None);
    assert_eq!(state.session.active_buffer().to_string(), "bcdefghij\n");
    apply_keys(&mut state, "@a");
    assert_eq!(state.session.active_buffer().to_string(), "cdefghij\n");
    apply_keys(&mut state, "@@");
    assert_eq!(state.session.active_buffer().to_string(), "defghij\n");
    apply_keys(&mut state, "2@a");
    assert_eq!(state.session.active_buffer().to_string(), "fghij\n");

    apply_keys(&mut state, "Qb@aQ");
    assert_eq!(state.session.active_buffer().to_string(), "ghij\n");
    apply_keys(&mut state, "@b");
    assert_eq!(state.session.active_buffer().to_string(), "hij\n");

    apply_keys(&mut state, "QAlQ0@a");
    assert_eq!(state.session.active_buffer().to_string(), "ij\n");
    assert_eq!(state.active_cursor_pos(), Pos::new(0, 1));
}

#[test]
fn split_popup_background_preserves_active_surface_buffer() {
    let _guard = global_test_state_lock().lock().unwrap();
    let (mut state, _path) = scratch_state("alpha\nbeta\n");
    state.set_viewport_size(80, 24);
    state.split_active_pane(SplitAxis::Vertical);
    let surface = state.session.open_ui_buffer("[surface]", "entry\n");

    state.sync_active_pane_view();

    assert_eq!(state.session.active_id(), surface);
    assert!(state.panes().iter().all(|pane| pane.buffer_id != surface));
}

#[test]
fn statusline_uses_background_buffer_for_surface_popups() {
    let _guard = global_test_state_lock().lock().unwrap();
    let (mut state, _path) = scratch_state("alpha\n");
    let background_id = state.session.active_id();

    run_command(&mut state, "about");

    assert_eq!(state.statusline_buffer_id(), background_id);
    assert_eq!(state.statusline_popup_label(), Some("about"));

    run_command(&mut state, "explorer");

    assert_eq!(state.statusline_buffer_id(), background_id);
    assert_eq!(state.statusline_popup_label(), Some("explorer"));
}

#[test]
fn splitting_starts_new_pane_at_top_without_dropping_syntax_cache() {
    let _guard = global_test_state_lock().lock().unwrap();
    let text = "fn main() {\n    let answer = 42;\n    println!(\"{answer}\");\n}\n";
    let (mut state, _path) = scratch_state(text);
    let buffer_id = state.session.active_id();
    let buffer = state.session.active_buffer().clone();
    let view = state.views.entry(buffer_id).or_default();
    view.cursor.cursor = Pos::new(2, 4);
    view.cursor.scroll_y_lines = 2;
    view.syntax_highlighter
        .replace_cache(SyntaxHighlighter::compute_cache(
            &buffer,
            SyntaxLanguage::Rust,
        ));
    assert!(view.syntax_highlighter.has_cache_for(SyntaxLanguage::Rust));

    state.split_active_pane(SplitAxis::Horizontal);

    let active_view = state.views.get(&buffer_id).expect("active view");
    assert_eq!(active_view.cursor.cursor, Pos::zero());
    assert_eq!(active_view.cursor.scroll_y_lines, 0);
    assert!(
        active_view
            .syntax_highlighter
            .has_cache_for(SyntaxLanguage::Rust)
    );
    let original_pane = state
        .panes()
        .iter()
        .find(|pane| pane.id == PaneId(0))
        .expect("original pane");
    assert_eq!(original_pane.view.cursor.cursor, Pos::new(2, 4));
    assert_eq!(original_pane.view.cursor.scroll_y_lines, 2);

    state.close_active_split();

    assert!(
        state
            .views
            .get(&buffer_id)
            .expect("restored view")
            .syntax_highlighter
            .has_cache_for(SyntaxLanguage::Rust)
    );
}

#[test]
fn split_motion_uses_active_pane_height_for_scrolloff() {
    let _guard = global_test_state_lock().lock().unwrap();
    let (mut state, _path) = scratch_state(&large_text(80));
    state.set_editor_area_size(80, 39);
    state.set_viewport_size(80, 40);

    state.split_active_pane(SplitAxis::Horizontal);
    assert_eq!(state.viewport_size().1, 20);

    for _ in 0..15 {
        state.apply_input(
            InputAction::Motion {
                motion: Motion::Down,
                count: 1,
            },
            80,
            state.viewport_size().1,
        );
    }

    let buffer_id = state.session.active_id();
    let split_scroll = state
        .views
        .get(&buffer_id)
        .expect("active view")
        .cursor
        .scroll_y_lines;
    assert!(split_scroll > 0);

    state.close_active_split();
    assert_eq!(state.viewport_size().1, 40);
}

#[test]
fn horizontal_split_preserves_source_cursor_and_scroll() {
    let _guard = global_test_state_lock().lock().unwrap();
    let (mut state, _path) = scratch_state(&large_text(80));
    let buffer_id = state.session.active_id();
    state.set_editor_area_size(80, 39);
    state.set_viewport_size(76, 40);
    state.views.entry(buffer_id).or_default().cursor.cursor = Pos::new(30, 4);

    state.split_active_pane(SplitAxis::Horizontal);

    let original_pane = state
        .panes()
        .iter()
        .find(|pane| pane.id == PaneId(0))
        .expect("original pane");
    assert_eq!(original_pane.view.cursor.cursor, Pos::new(30, 4));
    assert_eq!(original_pane.view.cursor.viewport_scroll(), (0, 0));
    assert_eq!(
        state
            .views
            .get(&buffer_id)
            .expect("active view")
            .cursor
            .cursor,
        Pos::zero()
    );
}

#[test]
fn vertical_split_preserves_source_cursor_and_scroll() {
    let _guard = global_test_state_lock().lock().unwrap();
    let text = "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789\n";
    let (mut state, _path) = scratch_state(text);
    let buffer_id = state.session.active_id();
    state.set_editor_area_size(80, 20);
    state.set_viewport_size(76, 21);
    state.views.entry(buffer_id).or_default().cursor.cursor = Pos::new(0, 60);

    state.split_active_pane(SplitAxis::Vertical);

    let original_pane = state
        .panes()
        .iter()
        .find(|pane| pane.id == PaneId(0))
        .expect("original pane");
    assert_eq!(original_pane.view.cursor.cursor, Pos::new(0, 60));
    assert_eq!(original_pane.view.cursor.viewport_scroll(), (0, 0));
    assert_eq!(
        state
            .views
            .get(&buffer_id)
            .expect("active view")
            .cursor
            .cursor,
        Pos::zero()
    );
}

fn large_text(lines: usize) -> String {
    let mut out = String::new();
    for i in 0..lines {
        out.push_str(&format!("line-{i:05} abcdefghijklmnopqrstuvwxyz\n"));
    }
    out
}

fn run_command(state: &mut EditorState, cmd: &str) {
    state.mode = EditorMode::Command;
    state.command_line = cmd.to_string();
    state.apply_input(InputAction::CommandEnter, 80, 24);
}

#[test]
fn configured_motion_sequence_is_replayed_through_editor_actions() {
    let (mut state, _path) = scratch_state(&large_text(20));

    state.apply_input(InputAction::ReplaySequence("10j".to_string()), 80, 24);

    assert_eq!(state.active_cursor_pos(), Pos::new(10, 0));
}

#[test]
fn configured_command_is_executed_through_command_line_parser() {
    let (mut state, _path) = scratch_state("hello\n");
    let active_id = state.session.active_id();
    state.mode = EditorMode::Visual;
    state.views.entry(active_id).or_default().visual_anchor = Some(Pos::zero());
    let display_name = state
        .session
        .summaries()
        .into_iter()
        .next()
        .expect("buffer summary")
        .display_name;

    state.apply_input(InputAction::RunCommand("ls".to_string()), 80, 24);

    assert_eq!(state.mode, EditorMode::Normal);
    assert!(
        state
            .views
            .get(&active_id)
            .is_some_and(|view| view.visual_anchor.is_none())
    );
    assert!(
        state
            .status_msg
            .as_deref()
            .is_some_and(|message| message.contains(&display_name))
    );
}

fn enter_command_mode(state: &mut EditorState) {
    state.apply_input(InputAction::EnterCommand, 80, 24);
}

fn wait_for_rust_syntax_cache(state: &mut EditorState, id: redox_core::BufferId) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        state.poll_analysis_results();
        if state
            .views
            .get(&id)
            .is_some_and(|view| view.syntax_highlighter.has_cache_for(SyntaxLanguage::Rust))
        {
            return;
        }
        std::thread::sleep(Duration::from_millis(1));
    }

    let view_exists = state.views.contains_key(&id);
    let has_rust_cache = state
        .views
        .get(&id)
        .is_some_and(|view| view.syntax_highlighter.has_cache_for(SyntaxLanguage::Rust));
    panic!(
        "rust syntax cache was not populated before deadline; view_exists={view_exists}, has_rust_cache={has_rust_cache}"
    );
}

fn wait_for_finder_popup(
    state: &mut EditorState,
    predicate: impl Fn(&FinderPopup) -> bool,
) -> FinderPopup {
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        state.poll_finder_results();
        if let Some(popup) = state.finder_popup()
            && predicate(&popup)
        {
            return popup;
        }
        std::thread::sleep(Duration::from_millis(1));
    }

    let popup = state.finder_popup();
    panic!("finder popup did not reach expected state before deadline; popup={popup:?}");
}

fn wait_for_finder_index_idle(state: &mut EditorState) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        state.poll_finder_results();
        if state.finder_index_worker.is_none() {
            return;
        }
        std::thread::sleep(Duration::from_millis(1));
    }

    panic!("finder index worker did not finish before deadline");
}

fn lock_global_test_state() -> std::sync::MutexGuard<'static, ()> {
    global_test_state_lock()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn with_global_test_state_lock<T>(f: impl FnOnce() -> T) -> T {
    let _lock = lock_global_test_state();
    f()
}

fn with_isolated_launch_env<T>(tag: &str, f: impl FnOnce(PathBuf) -> T + UnwindSafe) -> T {
    let _lock = lock_global_test_state();
    let root = temp_file_path(tag);
    fs::create_dir_all(&root).expect("failed to create temp root");
    let previous_cwd = std::env::current_dir().expect("failed to capture cwd");
    let previous_xdg = std::env::var_os("XDG_CONFIG_HOME");
    let previous_xdg_state = std::env::var_os("XDG_STATE_HOME");
    let config_root = root.join("config");
    let state_root = root.join("state");

    std::env::set_current_dir(&root).expect("failed to switch cwd");
    unsafe {
        std::env::set_var("XDG_CONFIG_HOME", &config_root);
        std::env::set_var("XDG_STATE_HOME", &state_root);
    }

    let result = panic::catch_unwind(|| f(root.clone()));

    std::env::set_current_dir(&previous_cwd).expect("failed to restore cwd");
    match previous_xdg {
        Some(value) => unsafe {
            std::env::set_var("XDG_CONFIG_HOME", value);
        },
        None => unsafe {
            std::env::remove_var("XDG_CONFIG_HOME");
        },
    }
    match previous_xdg_state {
        Some(value) => unsafe {
            std::env::set_var("XDG_STATE_HOME", value);
        },
        None => unsafe {
            std::env::remove_var("XDG_STATE_HOME");
        },
    }
    let _ = fs::remove_dir_all(&root);

    match result {
        Ok(value) => value,
        Err(err) => panic::resume_unwind(err),
    }
}

fn with_path_prefix<T>(dir: &std::path::Path, f: impl FnOnce() -> T) -> T {
    let previous_path = std::env::var_os("PATH");
    let mut paths = vec![dir.to_path_buf()];
    if let Some(existing) = previous_path.as_ref() {
        paths.extend(std::env::split_paths(existing));
    }
    let joined = std::env::join_paths(paths).expect("failed to join PATH");
    unsafe {
        std::env::set_var("PATH", &joined);
    }

    let result = panic::catch_unwind(std::panic::AssertUnwindSafe(f));

    match previous_path {
        Some(value) => unsafe {
            std::env::set_var("PATH", value);
        },
        None => unsafe {
            std::env::remove_var("PATH");
        },
    }

    match result {
        Ok(value) => value,
        Err(err) => panic::resume_unwind(err),
    }
}

fn write_executable(path: &std::path::Path, script: &str) {
    fs::write(path, script).expect("failed to write executable");
    let mut permissions = fs::metadata(path)
        .expect("failed to stat executable")
        .permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(path, permissions).expect("failed to chmod executable");
}

#[test]
fn normal_mode_paste_inserts_text_and_marks_dirty() {
    let (mut state, _path) = scratch_state("hello");

    state.apply_input(InputAction::Paste(" world".to_string()), 80, 24);

    assert_eq!(state.session.active_buffer().to_string(), " worldhello");
    assert!(state.session.active_meta().dirty);
}

#[test]
fn quick_pin_current_file_opens_selector_before_persisting() {
    with_isolated_launch_env("quick_pin_current_file_selector", |root| {
        let file_path = root.join("alpha.txt");
        fs::write(&file_path, "alpha\n").expect("failed to write file");

        let session = EditorSession::open_initial_file(&file_path).expect("failed to open session");
        let mut state = EditorState::new(session);
        state.apply_input(InputAction::QuickPinCurrentFile, 80, 24);

        assert_eq!(state.mode, EditorMode::PinSelect);
        let popup = state.pin_selector_popup().expect("pin selector popup");
        assert_eq!(popup.path_label, "alpha.txt");
        assert_eq!(popup.selected, 0);

        state.apply_input(InputAction::PinSelectorAssign, 80, 24);

        let canonical = fs::canonicalize(&file_path).expect("canonical path");
        assert_eq!(
            state.pinned_files_for_test(),
            std::slice::from_ref(&canonical)
        );

        let state_path = root.join("state").join("redox").join("pinned-files.json");
        let saved = fs::read_to_string(state_path).expect("failed to read pin file");
        assert!(saved.contains(&canonical.display().to_string()));
        assert_eq!(state.mode, EditorMode::Normal);
    });
}

#[test]
fn pinned_files_save_as_json_array_atomically() {
    with_isolated_launch_env("pinned_files_save_json", |root| {
        let file_path = root.join("line\nbreak.txt");
        fs::write(&file_path, "alpha\n").expect("failed to write file");

        let session = EditorSession::open_initial_file(&file_path).expect("failed to open session");
        let mut state = EditorState::new(session);
        state.apply_input(InputAction::QuickPinCurrentFile, 80, 24);
        state.apply_input(InputAction::AssignPinSlot { slot: 2 }, 80, 24);

        let canonical = fs::canonicalize(&file_path).expect("canonical path");
        let state_file = root.join("state").join("redox").join("pinned-files.json");
        let saved = fs::read_to_string(&state_file).expect("failed to read pin file");
        let slots: Vec<Option<String>> =
            serde_json::from_str(&saved).expect("pin file should be JSON");
        assert_eq!(slots.len(), 5);
        assert_eq!(slots[0], None);
        assert_eq!(slots[1], None);
        assert_eq!(slots[2], Some(canonical.display().to_string()));
        assert!(!state_file.with_extension("tmp").exists());

        let session = EditorSession::open_initial_file(&file_path).expect("failed to reopen file");
        let reloaded = EditorState::new(session);
        assert_eq!(
            reloaded.pin_slots_for_test(),
            vec![None, None, Some(canonical), None, None]
        );
    });
}

#[test]
fn projects_keep_their_own_pinboard_seeded_from_the_global_one() {
    with_isolated_launch_env("pinned_files_per_project", |root| {
        let project_root = fs::canonicalize(&root).unwrap().join("project");
        fs::create_dir_all(project_root.join(".git")).unwrap();
        let inside = project_root.join("inside.txt");
        let outside = fs::canonicalize(&root).unwrap().join("outside.txt");
        for path in [&inside, &outside] {
            fs::write(path, "alpha\n").unwrap();
        }
        let global = root.join("state").join("redox").join("pinned-files.json");
        fs::create_dir_all(global.parent().unwrap()).unwrap();
        let global_pins = serde_json::json!([outside, inside, null, null, null]).to_string();
        fs::write(&global, &global_pins).unwrap();

        // The project starts from the global pins inside it.
        let session = EditorSession::open_initial_file(&inside).unwrap();
        let mut state = EditorState::new(session);
        let project = crate::project::Project::locate(&project_root);
        state.attach_project(project.clone());
        assert_eq!(
            state.pin_slots_for_test(),
            vec![None, Some(inside.clone()), None, None, None]
        );

        // Changes go to the project; the global pinboard stays as it was.
        state.apply_input(InputAction::QuickPinCurrentFile, 80, 24);
        state.apply_input(InputAction::AssignPinSlot { slot: 3 }, 80, 24);
        assert_eq!(fs::read_to_string(&global).unwrap(), global_pins);
        let saved = fs::read_to_string(project_root.join(".redox/pinboard.json")).unwrap();
        let slots: Vec<Option<PathBuf>> = serde_json::from_str(&saved).unwrap();
        assert_eq!(slots, vec![None, None, None, Some(inside.clone()), None]);

        let session = EditorSession::open_initial_file(&inside).unwrap();
        let mut reloaded = EditorState::new(session);
        reloaded.attach_project(project);
        assert_eq!(reloaded.pin_slots_for_test(), slots);
    });
}

#[test]
fn pinned_files_load_legacy_format_without_trimming_paths() {
    with_isolated_launch_env("pinned_files_legacy_trailing_space", |root| {
        let file_path = root.join("trail   ");
        fs::write(&file_path, "alpha\n").expect("failed to write file");
        let canonical = fs::canonicalize(&file_path).expect("canonical path");

        let config_file = root.join("config").join("redox").join("pinned_files.txt");
        fs::create_dir_all(config_file.parent().expect("pin config dir"))
            .expect("failed to create config dir");
        fs::write(&config_file, format!("-\n{}\n", file_path.display()))
            .expect("failed to write legacy pin file");

        let session = EditorSession::open_initial_file(&file_path).expect("failed to open session");
        let state = EditorState::new(session);

        assert_eq!(
            state.pin_slots_for_test(),
            vec![None, Some(canonical), None, None, None]
        );
    });
}

#[test]
fn pinned_files_load_json_before_legacy_format() {
    with_isolated_launch_env("pinned_files_load_json", |root| {
        let first_path = root.join("first.txt");
        let extra_path = root.join("extra.txt");
        fs::write(&first_path, "first\n").expect("failed to write first file");
        fs::write(&extra_path, "extra\n").expect("failed to write extra file");
        let canonical = fs::canonicalize(&first_path).expect("canonical path");

        let config_file = root.join("config").join("redox").join("pinned_files.txt");
        fs::create_dir_all(config_file.parent().expect("pin config dir"))
            .expect("failed to create config dir");
        let saved = serde_json::json!([
            null,
            first_path.display().to_string(),
            "-",
            "relative.txt",
            first_path.display().to_string(),
            extra_path.display().to_string()
        ]);
        fs::write(&config_file, saved.to_string()).expect("failed to write JSON pin file");

        let session =
            EditorSession::open_initial_file(&first_path).expect("failed to open session");
        let state = EditorState::new(session);

        assert_eq!(
            state.pin_slots_for_test(),
            vec![None, Some(canonical), None, None, None]
        );
    });
}

#[test]
fn finder_does_not_open_while_explorer_popup_is_active() {
    with_global_test_state_lock(|| {
        let session = EditorSession::open_initial_unnamed().expect("failed to open session");
        let mut state = EditorState::new(session);
        state
            .open_explorer_at_path(state.session.launch_dir().to_path_buf())
            .expect("failed to open explorer");

        assert!(state.explorer_popup().is_some());

        state.apply_input(InputAction::OpenFinder, 80, 24);

        assert!(state.explorer_popup().is_some());
        assert!(state.finder_popup().is_none());
        assert_eq!(state.mode, EditorMode::Normal);
    });
}

#[test]
fn quick_pin_does_not_open_pinboard_while_perf_popup_is_active() {
    let (mut state, _path) = scratch_state("alpha\n");
    state.command_toggle_perf();

    assert!(state.perf_popup().is_some());

    state.apply_input(InputAction::QuickPinCurrentFile, 80, 24);

    assert!(state.perf_popup().is_some());
    assert!(state.pin_selector_popup().is_none());
    assert_eq!(state.mode, EditorMode::Normal);
}

#[test]
fn open_pinned_slot_from_normal_mode_opens_file_without_changing_launch_dir() {
    with_isolated_launch_env("open_pinned_slot_normal_mode", |root| {
        let first_path = root.join("first.txt");
        let second_path = root.join("second.txt");
        fs::write(&first_path, "first\n").expect("failed to write first file");
        fs::write(&second_path, "second\n").expect("failed to write second file");

        let session =
            EditorSession::open_initial_file(&first_path).expect("failed to open session");
        let mut state = EditorState::new(session);
        let launch_dir = state.session.launch_dir().to_path_buf();

        let _ = state
            .session
            .open_file(&second_path)
            .expect("failed to switch file");
        state.apply_input(InputAction::QuickPinCurrentFile, 80, 24);
        state.apply_input(InputAction::PinSelectorAssign, 80, 24);

        let _ = state
            .session
            .open_file(&first_path)
            .expect("failed to return to first file");
        state.apply_input(InputAction::OpenPinnedSlot { slot: 0 }, 80, 24);

        let second_canonical = fs::canonicalize(&second_path).expect("second canonical");
        assert_eq!(
            state.session.active_meta().path.as_deref(),
            Some(second_canonical.as_path())
        );
        assert_eq!(state.session.launch_dir(), launch_dir.as_path());
    });
}

#[test]
fn open_pinned_slot_from_visual_mode_clears_visual_state() {
    with_isolated_launch_env("open_pinned_slot_visual_mode", |root| {
        let first_path = root.join("first.txt");
        let second_path = root.join("second.txt");
        fs::write(&first_path, "first\n").expect("failed to write first file");
        fs::write(&second_path, "second\n").expect("failed to write second file");

        let session =
            EditorSession::open_initial_file(&first_path).expect("failed to open session");
        let mut state = EditorState::new(session);

        let _ = state
            .session
            .open_file(&second_path)
            .expect("failed to switch to second file");
        state.apply_input(InputAction::QuickPinCurrentFile, 80, 24);
        state.apply_input(InputAction::PinSelectorAssign, 80, 24);

        let _ = state
            .session
            .open_file(&first_path)
            .expect("failed to return to first file");
        state.apply_input(InputAction::SetMode(EditorMode::Visual), 80, 24);
        assert_eq!(state.mode, EditorMode::Visual);
        assert!(state.active_visual_selection().is_some());

        state.apply_input(InputAction::OpenPinnedSlot { slot: 0 }, 80, 24);

        let second_canonical = fs::canonicalize(&second_path).expect("second canonical");
        assert_eq!(state.mode, EditorMode::Normal);
        assert!(state.active_visual_selection().is_none());
        assert_eq!(
            state.session.active_meta().path.as_deref(),
            Some(second_canonical.as_path())
        );
    });
}

#[test]
fn failed_pin_assignment_rolls_back_and_keeps_selector_open() {
    with_isolated_launch_env("pin_assignment_save_failure", |root| {
        let state_blocker = root.join("state");
        fs::write(&state_blocker, "not a directory\n").expect("failed to write state blocker");
        let file_path = root.join("alpha.txt");
        fs::write(&file_path, "alpha\n").expect("failed to write file");

        let session = EditorSession::open_initial_file(&file_path).expect("failed to open session");
        let mut state = EditorState::new(session);

        state.apply_input(InputAction::QuickPinCurrentFile, 80, 24);
        state.apply_input(InputAction::PinSelectorAssign, 80, 24);

        assert_eq!(state.mode, EditorMode::PinSelect);
        assert!(state.pin_selector_popup().is_some());
        assert!(state.pinned_files_for_test().is_empty());
        assert!(
            state
                .status_msg
                .as_deref()
                .is_some_and(|msg| msg.starts_with("pin save failed:"))
        );
    });
}

#[test]
fn failed_pin_reorder_rolls_back_in_memory_slots() {
    with_isolated_launch_env("pin_reorder_save_failure", |root| {
        let first_path = root.join("first.txt");
        let second_path = root.join("second.txt");
        fs::write(&first_path, "first\n").expect("failed to write first file");
        fs::write(&second_path, "second\n").expect("failed to write second file");

        let session =
            EditorSession::open_initial_file(&first_path).expect("failed to open session");
        let mut state = EditorState::new(session);

        state.apply_input(InputAction::QuickPinCurrentFile, 80, 24);
        state.apply_input(InputAction::PinSelectorAssign, 80, 24);
        let _ = state
            .session
            .open_file(&second_path)
            .expect("failed to switch to second file");
        state.apply_input(InputAction::QuickPinCurrentFile, 80, 24);
        state.apply_input(InputAction::PinSelectorAssign, 80, 24);

        let original_slots = state.pin_slots_for_test();
        let state_file = root.join("state").join("redox").join("pinned-files.json");
        fs::remove_file(&state_file).expect("failed to remove pin file");
        fs::remove_dir(state_file.parent().expect("pin state dir"))
            .expect("failed to remove pin state dir");
        fs::write(
            state_file.parent().expect("pin state dir"),
            "not a directory\n",
        )
        .expect("failed to write state blocker");

        state.apply_input(InputAction::QuickPinCurrentFile, 80, 24);
        state.apply_input(InputAction::PinSelectorReorderUp, 80, 24);

        assert_eq!(state.mode, EditorMode::PinSelect);
        assert_eq!(state.pin_slots_for_test(), original_slots);
        assert!(
            state
                .status_msg
                .as_deref()
                .is_some_and(|msg| msg.starts_with("pin save failed:"))
        );
    });
}

#[test]
fn explorer_stays_in_previous_context_after_opening_pinned_file() {
    with_isolated_launch_env(
        "explorer_stays_in_previous_context_after_pinned_open",
        |root| {
            let left_dir = root.join("left");
            let right_dir = root.join("right");
            fs::create_dir_all(&left_dir).expect("failed to create left dir");
            fs::create_dir_all(&right_dir).expect("failed to create right dir");

            let left_file = left_dir.join("left.txt");
            let pinned_file = right_dir.join("pinned.txt");
            fs::write(&left_file, "left\n").expect("failed to write left file");
            fs::write(&pinned_file, "pinned\n").expect("failed to write pinned file");

            let session =
                EditorSession::open_initial_file(&left_file).expect("failed to open session");
            let mut state = EditorState::new(session);

            let _ = state
                .session
                .open_file(&pinned_file)
                .expect("failed to switch to pinned file");
            state.apply_input(InputAction::QuickPinCurrentFile, 80, 24);
            state.apply_input(InputAction::PinSelectorAssign, 80, 24);

            let _ = state
                .session
                .open_file(&left_file)
                .expect("failed to return to left file");
            state.apply_input(InputAction::OpenPinnedSlot { slot: 0 }, 80, 24);

            let pinned_canonical = fs::canonicalize(&pinned_file).expect("pinned canonical");
            assert_eq!(
                state.session.active_meta().path.as_deref(),
                Some(pinned_canonical.as_path())
            );

            state.apply_input(InputAction::OpenExplorer, 80, 24);

            let popup = state.explorer_popup().expect("explorer popup");
            assert_eq!(
                popup.dir_path,
                fs::canonicalize(&root).expect("root canonical")
            );
        },
    );
}

#[test]
fn quick_pin_enters_selector_when_pin_list_is_full() {
    with_isolated_launch_env("quick_pin_full_selector", |root| {
        let files = (0..6)
            .map(|idx| {
                let path = root.join(format!("file-{idx}.txt"));
                fs::write(&path, format!("file-{idx}\n")).expect("failed to write file");
                path
            })
            .collect::<Vec<_>>();

        let session = EditorSession::open_initial_file(&files[0]).expect("failed to open session");
        let mut state = EditorState::new(session);

        state.apply_input(InputAction::QuickPinCurrentFile, 80, 24);
        state.apply_input(InputAction::PinSelectorAssign, 80, 24);
        for path in &files[1..5] {
            let _ = state
                .session
                .open_file(path)
                .expect("failed to switch file");
            state.apply_input(InputAction::QuickPinCurrentFile, 80, 24);
            state.apply_input(InputAction::PinSelectorAssign, 80, 24);
        }

        let _ = state
            .session
            .open_file(&files[5])
            .expect("failed to switch file");
        state.apply_input(InputAction::QuickPinCurrentFile, 80, 24);

        assert_eq!(state.mode, EditorMode::PinSelect);
        assert!(state.pin_selector_popup().is_some());

        state.apply_input(InputAction::AssignPinSlot { slot: 1 }, 80, 24);

        let expected = vec![
            fs::canonicalize(&files[0]).expect("pin 0"),
            fs::canonicalize(&files[5]).expect("pin 5"),
            fs::canonicalize(&files[2]).expect("pin 2"),
            fs::canonicalize(&files[3]).expect("pin 3"),
            fs::canonicalize(&files[4]).expect("pin 4"),
        ];
        assert_eq!(state.pinned_files_for_test(), expected.as_slice());
        assert_eq!(state.mode, EditorMode::Normal);
    });
}

#[test]
fn pin_selector_can_assign_directly_to_empty_later_slot() {
    with_isolated_launch_env("pin_selector_assign_empty_later_slot", |root| {
        let file_path = root.join("alpha.txt");
        fs::write(&file_path, "alpha\n").expect("failed to write file");

        let session = EditorSession::open_initial_file(&file_path).expect("failed to open session");
        let mut state = EditorState::new(session);

        state.apply_input(InputAction::QuickPinCurrentFile, 80, 24);
        state.apply_input(InputAction::AssignPinSlot { slot: 3 }, 80, 24);

        let canonical = fs::canonicalize(&file_path).expect("canonical path");
        assert_eq!(
            state.pin_slots_for_test(),
            vec![None, None, None, Some(canonical.clone()), None,]
        );
        assert_eq!(state.pinned_files_for_test(), vec![canonical]);

        state.apply_input(InputAction::OpenFinder, 80, 24);
        let popup = state.finder_popup().expect("finder popup");
        assert_eq!(popup.entries[0].hotkey.as_deref(), Some("Ctrl+4"));
    });
}

#[test]
fn pin_manager_reorders_and_deletes_existing_pins() {
    with_isolated_launch_env("pin_manager_reorders_and_deletes", |root| {
        let files = (0..3)
            .map(|idx| {
                let path = root.join(format!("pin-{idx}.txt"));
                fs::write(&path, format!("pin-{idx}\n")).expect("failed to write pinned file");
                path
            })
            .collect::<Vec<_>>();

        let session = EditorSession::open_initial_file(&files[0]).expect("failed to open session");
        let mut state = EditorState::new(session);

        for path in &files {
            let _ = state
                .session
                .open_file(path)
                .expect("failed to open pinned file");
            state.apply_input(InputAction::QuickPinCurrentFile, 80, 24);
            state.apply_input(InputAction::PinSelectorAssign, 80, 24);
        }

        let _ = state
            .session
            .open_file(&files[0])
            .expect("failed to return to first file");
        state.apply_input(InputAction::QuickPinCurrentFile, 80, 24);

        assert_eq!(state.mode, EditorMode::PinSelect);
        let popup = state.pin_selector_popup().expect("pin manager popup");
        assert_eq!(popup.selected, 0);

        state.apply_input(InputAction::PinSelectorMoveNext, 80, 24);
        state.apply_input(InputAction::PinSelectorReorderDown, 80, 24);

        let pinned = state.pinned_files_for_test();
        assert_eq!(
            pinned[0],
            fs::canonicalize(&files[0]).expect("pin 0 canonical")
        );
        assert_eq!(
            pinned[1],
            fs::canonicalize(&files[2]).expect("pin 2 canonical")
        );
        assert_eq!(
            pinned[2],
            fs::canonicalize(&files[1]).expect("pin 1 canonical")
        );

        state.apply_input(InputAction::PinSelectorDeleteSelected, 80, 24);

        let pinned = state.pinned_files_for_test();
        assert_eq!(pinned.len(), 2);
        assert_eq!(
            pinned[0],
            fs::canonicalize(&files[0]).expect("pin 0 canonical after delete")
        );
        assert_eq!(
            pinned[1],
            fs::canonicalize(&files[2]).expect("pin 2 canonical after delete")
        );
        assert_eq!(state.mode, EditorMode::PinSelect);
    });
}

#[test]
fn finder_shows_pins_and_filters_files() {
    with_isolated_launch_env("finder_shows_pins_and_filters_files", |root| {
        let main_path = root.join("src").join("main.rs");
        let lib_path = root.join("src").join("lib.rs");
        let notes_path = root.join("notes.md");
        fs::create_dir_all(main_path.parent().expect("src dir")).expect("failed to create src");
        fs::write(&main_path, "/* comment\ncontinued */\nfn main() {}\n")
            .expect("failed to write main");
        fs::write(&lib_path, "pub fn lib() {}\n").expect("failed to write lib");
        fs::write(&notes_path, "# Notes\n").expect("failed to write notes");

        let session =
            EditorSession::open_initial_file(&notes_path).expect("failed to open session");
        let mut state = EditorState::new(session);
        state.apply_input(InputAction::QuickPinCurrentFile, 80, 24);
        state.apply_input(InputAction::PinSelectorAssign, 80, 24);
        let _ = state
            .session
            .open_file(&main_path)
            .expect("failed to switch file");
        state.apply_input(InputAction::QuickPinCurrentFile, 80, 24);
        state.apply_input(InputAction::PinSelectorAssign, 80, 24);

        state.apply_input(InputAction::OpenFinder, 80, 24);
        let popup = state.finder_popup().expect("finder popup");
        assert!(popup.entries[0].is_pinned);
        assert!(popup.entries[1].is_pinned);
        assert_eq!(popup.selected, popup.entries.len().saturating_sub(1));

        for ch in "sma".chars() {
            state.apply_input(InputAction::FinderChar(ch), 80, 24);
        }
        let popup = wait_for_finder_popup(&mut state, |popup| popup.result_count == 1);
        let preview = popup.preview.as_ref().expect("file preview");
        assert!(
            preview.syntax_spans[1]
                .iter()
                .any(|span| span.role == crate::ui::style::SyntaxRole::Comment)
        );
        assert!(
            preview.syntax_spans[2]
                .iter()
                .any(|span| span.start_byte == 0
                    && span.role == crate::ui::style::SyntaxRole::Keyword)
        );
        assert_eq!(popup.result_count, 1);
        assert_eq!(popup.selected, popup.entries.len().saturating_sub(1));
        assert!(
            popup
                .entries
                .iter()
                .any(|entry| entry.label.contains("src/main.rs"))
        );

        state.finder_select_path(&notes_path);
        state.apply_input(InputAction::FinderBackspace, 80, 24);
        let popup = state.finder_popup().expect("finder popup");
        let selected = &popup.entries[popup.selected];
        assert_eq!(popup.preview.as_ref().unwrap().title, selected.label);

        wait_for_finder_index_idle(&mut state);
        state.apply_input(InputAction::FinderChar('!'), 80, 24);
        let popup = state.finder_popup().expect("finder popup");
        assert_eq!(popup.result_count, 0);
        assert!(popup.entries.iter().all(|entry| entry.is_pinned));
        let mut window = crate::tests::TestWindow::new(100, 30);
        let layout =
            crate::ui::draw_finder_popup(&popup, &crate::ui::UiStyle::default(), &mut window)
                .unwrap();
        let results = layout.frames[0];
        let pinned_count = popup.entries.len() as u16;
        let message_row = results.y + 1 + pinned_count + (results.height - 3 - pinned_count) / 2;
        assert!(window.row_text(message_row).contains("<no matches>"));
    });
}

#[test]
fn finder_reopens_from_cache_and_refreshes_stale_paths() {
    with_isolated_launch_env("finder_reopens_from_cache", |root| {
        let keep_path = root.join("keep.rs");
        let stale_path = root.join("stale.rs");
        fs::write(&keep_path, "keep\n").expect("failed to write kept file");
        fs::write(&stale_path, "stale\n").expect("failed to write stale file");

        let session = EditorSession::open_initial_file(&keep_path).expect("failed to open session");
        let mut state = EditorState::new(session);

        state.apply_input(InputAction::OpenFinder, 80, 24);
        wait_for_finder_index_idle(&mut state);
        let popup = state.finder_popup().expect("finder popup");
        assert_eq!(popup.result_count, 2);

        state.apply_input(InputAction::FinderCancel, 80, 24);
        fs::remove_file(&stale_path).expect("failed to remove stale file");

        state.apply_input(InputAction::OpenFinder, 80, 24);
        let cached_popup = state.finder_popup().expect("cached finder popup");
        assert_eq!(cached_popup.result_count, 2);
        assert!(
            cached_popup
                .entries
                .iter()
                .any(|entry| entry.label == "stale.rs")
        );

        wait_for_finder_index_idle(&mut state);
        let refreshed_popup = state.finder_popup().expect("refreshed finder popup");
        assert_eq!(refreshed_popup.result_count, 1);
        assert!(
            refreshed_popup
                .entries
                .iter()
                .all(|entry| entry.label != "stale.rs")
        );
    });
}

#[test]
fn command_history_up_and_down_restore_previous_draft() {
    let (mut state, _path) = scratch_state("hello\n");

    run_command(&mut state, "ls");
    run_command(&mut state, "about");

    enter_command_mode(&mut state);
    state.apply_input(InputAction::CommandChar('e'), 80, 24);
    state.apply_input(InputAction::CommandChar(' '), 80, 24);

    state.apply_input(InputAction::CommandHistoryPrev, 80, 24);
    assert_eq!(state.command_line, "about");

    state.apply_input(InputAction::CommandHistoryPrev, 80, 24);
    assert_eq!(state.command_line, "ls");

    state.apply_input(InputAction::CommandHistoryNext, 80, 24);
    assert_eq!(state.command_line, "about");

    state.apply_input(InputAction::CommandHistoryNext, 80, 24);
    assert_eq!(state.command_line, "e ");
}

#[test]
fn command_history_editing_recalled_entry_detaches_navigation() {
    let (mut state, _path) = scratch_state("hello\n");

    run_command(&mut state, "ls");
    run_command(&mut state, "about");

    enter_command_mode(&mut state);
    state.command_line = "e".to_string();
    state.apply_input(InputAction::CommandHistoryPrev, 80, 24);
    assert_eq!(state.command_line, "about");

    state.apply_input(InputAction::CommandChar('!'), 80, 24);
    assert_eq!(state.command_line, "about!");

    state.apply_input(InputAction::CommandHistoryNext, 80, 24);
    assert_eq!(state.command_line, "about!");
}

#[test]
fn invalidate_render_caches_keeps_stale_delimiters_for_display_until_worker_result() {
    let mut view = BufferViewState::default();
    let before = TextBuffer::from_text("{ alpha }");
    let after = TextBuffer::from_text("plain text");
    let rust_buffer = TextBuffer::from_text("fn main() {\n    answer();\n}\n");

    view.delimiter_pair_cache
        .install(crate::ui::overlays::compute_delimiter_analysis(&before));
    view.syntax_highlighter
        .replace_cache(SyntaxHighlighter::compute_cache(
            &rust_buffer,
            SyntaxLanguage::Rust,
        ));
    assert_eq!(view.delimiter_pair_cache.get().expect("analysis").len(), 1);
    assert!(view.syntax_highlighter.has_cache_for(SyntaxLanguage::Rust));
    let fresh_scope = view
        .syntax_highlighter
        .active_scope_for_display_cached(
            &rust_buffer,
            Some(SyntaxLanguage::Rust),
            view.analysis_version,
            Pos::new(1, 4),
        )
        .expect("fresh scope");

    let previous_version = view.analysis_version;
    view.invalidate_render_caches();

    assert_ne!(view.analysis_version, previous_version);
    assert!(view.delimiter_pair_cache.has_stale_analysis());
    assert!(!view.delimiter_pair_cache.has_fresh_analysis());
    assert!(view.delimiter_pair_cache.get().is_none());
    assert_eq!(
        view.delimiter_pair_cache
            .get_for_display()
            .expect("display analysis")
            .len(),
        1
    );
    assert!(
        view.syntax_highlighter
            .has_stale_cache_for(SyntaxLanguage::Rust)
    );
    assert!(
        view.syntax_highlighter
            .has_any_cache_for(SyntaxLanguage::Rust)
    );
    assert!(!view.syntax_highlighter.has_cache_for(SyntaxLanguage::Rust));
    assert!(
        view.syntax_highlighter
            .visible_line_spans_cached(Some(SyntaxLanguage::Rust), 0, 1)
            .is_some()
    );
    assert_eq!(
        view.syntax_highlighter.active_scope_for_display_cached(
            &rust_buffer,
            Some(SyntaxLanguage::Rust),
            view.analysis_version,
            Pos::new(1, 4),
        ),
        Some(fresh_scope)
    );

    view.syntax_highlighter
        .replace_cache(SyntaxHighlighter::compute_cache(
            &rust_buffer,
            SyntaxLanguage::Rust,
        ));
    assert!(view.syntax_highlighter.has_cache_for(SyntaxLanguage::Rust));

    view.delimiter_pair_cache
        .install(crate::ui::overlays::compute_delimiter_analysis(&after));
    assert!(view.delimiter_pair_cache.has_fresh_analysis());
    assert!(
        view.delimiter_pair_cache
            .get()
            .expect("analysis")
            .is_empty()
    );
}

#[test]
fn stale_analysis_results_are_dropped() {
    let (mut state, _path) = scratch_state("plain text");
    let active_id = state.session.active_id();
    let current_version = {
        let view = state.views.entry(active_id).or_default();
        view.invalidate_render_caches();
        view.analysis_version
    };

    state.apply_analysis_result(analysis::AnalysisResult::Delimiters {
        request_id: 1,
        buffer_id: active_id,
        version: current_version,
        delimiter_analysis: crate::ui::overlays::compute_delimiter_analysis(
            state.session.active_buffer(),
        ),
    });
    state.apply_analysis_result(analysis::AnalysisResult::Delimiters {
        request_id: 2,
        buffer_id: active_id,
        version: current_version.saturating_sub(1),
        delimiter_analysis: crate::ui::overlays::compute_delimiter_analysis(
            &TextBuffer::from_text("{ stale }"),
        ),
    });

    let view = state
        .views
        .get_mut(&active_id)
        .expect("missing active view");
    assert!(
        view.delimiter_pair_cache
            .get()
            .expect("analysis")
            .is_empty()
    );
}

#[test]
fn normal_mode_system_clipboard_paste_sanitizes_text_and_updates_cursor() {
    let cases = [
        ("plain", "abcd", "XY", "abXYcd", Pos::new(0, 4)),
        (
            "crlf",
            "one\ntwo\n",
            "X\r\nY",
            "onX\nYe\ntwo\n",
            Pos::new(1, 1),
        ),
        (
            "controls",
            "abcd",
            "X\u{1b}Y\u{0008}Z",
            "abXYZcd",
            Pos::new(0, 5),
        ),
    ];

    for (case_name, initial_text, clipboard_text, expected_text, expected_cursor) in cases {
        let path = temp_file_path(&format!("paste_system_clipboard_{case_name}"));
        let mut state = state_with_text(path.clone(), initial_text);
        let buffer_id = state.session.active_id();
        state
            .views
            .get_mut(&buffer_id)
            .expect("missing view")
            .cursor
            .cursor = Pos::new(0, 1);

        state.apply_input(
            InputAction::PasteSystemClipboardText(clipboard_text.to_string()),
            80,
            24,
        );

        assert_eq!(
            state.session.active_buffer().to_string(),
            expected_text,
            "{case_name}"
        );
        assert_eq!(state.active_cursor_pos(), expected_cursor, "{case_name}");

        let _ = fs::remove_file(path);
    }
}
#[test]
fn normal_mode_operate_motion_supports_delete_to_line_end_and_start() {
    let (mut state, path) = scratch_state("  alpha\n");
    let id = state.session.active_id();
    state
        .views
        .get_mut(&id)
        .expect("missing view")
        .cursor
        .cursor = Pos::new(0, 4);

    state.apply_input(
        InputAction::OperateTarget {
            operator: TextObjectOperator::Delete,
            target: OperatorTarget::Motion {
                motion: Motion::LineEnd,
                count: 1,
            },
        },
        80,
        24,
    );

    assert_eq!(state.session.active_buffer().to_string(), "  al\n");
    assert_eq!(state.private_register, "pha");
    assert_eq!(state.active_cursor_pos(), Pos::new(0, 3));

    let mut state = state_with_text(path.to_path_buf(), "  alpha\n");
    let id = state.session.active_id();
    state
        .views
        .get_mut(&id)
        .expect("missing view")
        .cursor
        .cursor = Pos::new(0, 5);
    state.apply_input(
        InputAction::OperateTarget {
            operator: TextObjectOperator::Delete,
            target: OperatorTarget::Motion {
                motion: Motion::LineStart,
                count: 1,
            },
        },
        80,
        24,
    );

    assert_eq!(state.session.active_buffer().to_string(), "ha\n");
    assert_eq!(state.private_register, "  alp");
    assert_eq!(state.active_cursor_pos(), Pos::new(0, 0));
}

#[test]
fn paragraph_motions_skip_separator_runs_and_support_counts_and_visual_modes() {
    let path = temp_file_path("paragraph_motions");
    for mode in [
        EditorMode::Normal,
        EditorMode::Visual,
        EditorMode::VisualLine,
        EditorMode::VisualBlock,
    ] {
        for (start, keys, expected) in [
            (Pos::zero(), "}", Pos::new(2, 0)),
            (Pos::new(1, 1), "}", Pos::new(2, 0)),
            (Pos::new(2, 0), "}", Pos::new(6, 0)),
            (Pos::new(3, 1), "}", Pos::new(6, 0)),
            (Pos::zero(), "2}", Pos::new(6, 0)),
            (Pos::new(4, 1), "{", Pos::new(3, 0)),
            (Pos::new(5, 1), "{", Pos::new(3, 0)),
            (Pos::new(3, 1), "{", Pos::zero()),
            (Pos::new(7, 1), "2{", Pos::new(3, 0)),
            (Pos::new(7, 1), "99{", Pos::zero()),
            (Pos::new(0, 1), "{", Pos::zero()),
            (Pos::zero(), "{", Pos::zero()),
        ] {
            let mut state = state_with_text(path.clone(), "one\ntwo\n\n \t\nthree\nfour\n\n猫yz");
            let buffer_id = state.session.active_id();
            state.views.get_mut(&buffer_id).unwrap().cursor.cursor = start;
            state.apply_input(InputAction::SetMode(mode), 80, 24);
            apply_keys(&mut state, keys);
            assert_eq!(
                state.active_cursor_pos(),
                expected,
                "{mode:?}: {start:?}, {keys}"
            );
            assert_eq!(state.mode, mode, "{keys}");
        }
    }
    for (text, keys, expected) in [
        ("", "}{", Pos::zero()),
        ("猫yz", "99}", Pos::new(0, 2)),
        ("one\n \t", "}", Pos::new(1, 0)),
        ("one\n \t", "2}", Pos::new(1, 1)),
        ("\n\n", "}", Pos::new(2, 0)),
        ("\n\none\n\nlast", "}", Pos::new(3, 0)),
        ("one\n\ntwo\n", "99}", Pos::new(3, 0)),
    ] {
        let mut state = state_with_text(path.clone(), text);
        apply_keys(&mut state, keys);
        assert_eq!(state.active_cursor_pos(), expected, "{text:?}: {keys}");
    }
    let _ = fs::remove_file(path);
}

#[test]
fn paragraph_operators_preserve_exclusive_boundaries_and_register_kinds() {
    let path = temp_file_path("paragraph_operators");
    let text = "one\ntwo\n\n\nthree\nfour\n\nfive";
    for (start, keys, expected_text, expected_register, register_kind, expected_mode) in [
        (
            Pos::zero(),
            "d}",
            "\n\nthree\nfour\n\nfive",
            "one\ntwo\n",
            RegisterKind::Line,
            EditorMode::Normal,
        ),
        (
            Pos::new(0, 1),
            "d}",
            "o\n\n\nthree\nfour\n\nfive",
            "ne\ntwo",
            RegisterKind::Char,
            EditorMode::Normal,
        ),
        (
            Pos::new(1, 1),
            "d}",
            "one\nt\n\n\nthree\nfour\n\nfive",
            "wo",
            RegisterKind::Char,
            EditorMode::Normal,
        ),
        (
            Pos::new(4, 0),
            "d{",
            "one\ntwo\n\nthree\nfour\n\nfive",
            "\n",
            RegisterKind::Line,
            EditorMode::Normal,
        ),
        (
            Pos::new(4, 1),
            "d{",
            "one\ntwo\n\nhree\nfour\n\nfive",
            "\nt",
            RegisterKind::Char,
            EditorMode::Normal,
        ),
        (
            Pos::new(7, 0),
            "d}",
            "one\ntwo\n\n\nthree\nfour\n\n",
            "five",
            RegisterKind::Char,
            EditorMode::Normal,
        ),
        (
            Pos::zero(),
            "2d}",
            "\nfive",
            "one\ntwo\n\n\nthree\nfour\n",
            RegisterKind::Line,
            EditorMode::Normal,
        ),
        (
            Pos::zero(),
            "d2}",
            "\nfive",
            "one\ntwo\n\n\nthree\nfour\n",
            RegisterKind::Line,
            EditorMode::Normal,
        ),
        (
            Pos::zero(),
            "2d2}",
            "",
            text,
            RegisterKind::Char,
            EditorMode::Normal,
        ),
        (
            Pos::zero(),
            "y}",
            text,
            "one\ntwo\n",
            RegisterKind::Line,
            EditorMode::Normal,
        ),
        (
            Pos::new(4, 0),
            "y{",
            text,
            "\n",
            RegisterKind::Line,
            EditorMode::Normal,
        ),
        (
            Pos::zero(),
            "c}",
            "\n\n\nthree\nfour\n\nfive",
            "one\ntwo\n",
            RegisterKind::Line,
            EditorMode::Insert,
        ),
        (
            Pos::zero(),
            "d}.",
            "\nfive",
            "\n\nthree\nfour\n",
            RegisterKind::Line,
            EditorMode::Normal,
        ),
        (
            Pos::zero(),
            "d{",
            text,
            "",
            RegisterKind::Char,
            EditorMode::Normal,
        ),
        (
            Pos::new(4, 0),
            "dip",
            "one\ntwo\n\n\n\nfive",
            "three\nfour\n",
            RegisterKind::Line,
            EditorMode::Normal,
        ),
        (
            Pos::new(4, 0),
            "dap",
            "one\ntwo\n\n\nfive",
            "three\nfour\n\n",
            RegisterKind::Line,
            EditorMode::Normal,
        ),
    ] {
        let mut state = state_with_text(path.clone(), text);
        let buffer_id = state.session.active_id();
        state.views.get_mut(&buffer_id).unwrap().cursor.cursor = start;
        apply_keys(&mut state, keys);
        assert_eq!(
            state.session.active_buffer().to_string(),
            expected_text,
            "{keys}: {start:?}"
        );
        assert_eq!(
            state.private_register, expected_register,
            "{keys}: {start:?}"
        );
        assert_eq!(
            state.private_register_kind, register_kind,
            "{keys}: {start:?}"
        );
        assert_eq!(state.mode, expected_mode, "{keys}: {start:?}");
    }
    let _ = fs::remove_file(path);
}

#[test]
fn character_search_repeats_preserve_direction_counts_and_mode() {
    let path = temp_file_path("character_search_repeats");
    for mode in [
        EditorMode::Normal,
        EditorMode::Visual,
        EditorMode::VisualLine,
        EditorMode::VisualBlock,
    ] {
        for (start_column, keys, expected_column) in [
            (0, ";", 0),
            (0, ",", 0),
            (0, "3;", 0),
            (0, "fé;", 3),
            (0, "fé;;,;", 5),
            (0, "fé;;,,;", 3),
            (0, "fé2;", 5),
            (0, "2fé;", 5),
            (0, "fé99;", 1),
            (0, "fél;", 3),
            (0, "féfz;", 1),
            (0, "fé;;Fé;", 1),
            (0, "té;", 2),
            (0, "té;;,;", 4),
            (0, "té2;", 2),
            (0, "2té;", 4),
            (0, "té4;", 6),
            (9, "Fé;", 5),
            (9, "Fé2;", 3),
            (9, "Fé;;,;", 3),
            (9, "Té;", 6),
            (9, "Té2;", 6),
            (9, "Té;;,;", 4),
        ] {
            let mut state = state_with_text(path.clone(), "aébécédéeé\né");
            let buffer_id = state.session.active_id();
            state.views.get_mut(&buffer_id).unwrap().cursor.cursor = Pos::new(0, start_column);
            state.apply_input(InputAction::SetMode(mode), 80, 24);
            apply_keys(&mut state, keys);
            assert_eq!(
                state.active_cursor_pos(),
                Pos::new(0, expected_column),
                "{mode:?}: {keys}"
            );
            assert_eq!(state.mode, mode, "{keys}");
        }
    }

    let mut state = state_with_text(path.clone(), "aébécédéeé\né");
    apply_keys(&mut state, "féf\u{1b};");
    assert_eq!(state.active_cursor_pos(), Pos::new(0, 3));
    state.apply_input(InputAction::EnterSearch, 80, 24);
    state.apply_input(InputAction::SearchChar('b'), 80, 24);
    state.apply_input(InputAction::SearchEnter, 80, 24);
    apply_keys(&mut state, ";");
    assert_eq!(state.active_cursor_pos(), Pos::new(0, 3));
    apply_keys(&mut state, "j;");
    assert_eq!(state.active_cursor_pos(), Pos::new(1, 0));

    let mut state = state_with_text(path.clone(), "aébécédéeé\né");
    state.apply_input(InputAction::ReplaySequence("fé".to_string()), 80, 24);
    apply_keys(&mut state, ";");
    assert_eq!(state.active_cursor_pos(), Pos::new(0, 3));
    let _ = fs::remove_file(path);
}

#[test]
fn character_search_repeats_support_operators_and_dot() {
    let path = temp_file_path("character_search_repeat_operators");
    for (start_column, keys, expected_text, expected_register, expected_column, expected_mode) in [
        (0, "féd;", "acédéeé\né", "ébé", 1, EditorMode::Normal),
        (0, "téd;", "écédéeé\né", "aéb", 0, EditorMode::Normal),
        (0, "téy;", "aébécédéeé\né", "aéb", 0, EditorMode::Normal),
        (
            0,
            "té2y2;",
            "aébécédéeé\né",
            "aébécéd",
            0,
            EditorMode::Normal,
        ),
        (9, "Téy;", "aébécédéeé\né", "dé", 8, EditorMode::Normal),
        (0, "yfé;", "aébécédéeé\né", "aé", 1, EditorMode::Normal),
        (0, "téc;", "écédéeé\né", "aéb", 0, EditorMode::Insert),
        (0, "fé2d2;", "a\né", "ébécédéeé", 0, EditorMode::Normal),
        (0, "féd;.", "adéeé\né", "cé", 1, EditorMode::Normal),
        (9, "Féd,", "aébécéd\né", "éeé", 6, EditorMode::Normal),
    ] {
        let mut state = state_with_text(path.clone(), "aébécédéeé\né");
        let buffer_id = state.session.active_id();
        state.views.get_mut(&buffer_id).unwrap().cursor.cursor = Pos::new(0, start_column);
        apply_keys(&mut state, keys);
        assert_eq!(
            state.session.active_buffer().to_string(),
            expected_text,
            "{keys}"
        );
        assert_eq!(state.private_register, expected_register, "{keys}");
        assert_eq!(
            state.active_cursor_pos(),
            Pos::new(0, expected_column),
            "{keys}"
        );
        assert_eq!(state.mode, expected_mode, "{keys}");
    }
    let _ = fs::remove_file(path);
}

#[test]
fn operator_find_and_till_char_apply_expected_ranges() {
    let (mut state, path) = scratch_state("abc def ghi\n");
    let id = state.session.active_id();
    state
        .views
        .get_mut(&id)
        .expect("missing view")
        .cursor
        .cursor = Pos::new(0, 0);

    state.apply_input(
        InputAction::OperateTarget {
            operator: TextObjectOperator::Delete,
            target: OperatorTarget::Motion {
                motion: Motion::TillChar('g'),
                count: 1,
            },
        },
        80,
        24,
    );

    assert_eq!(state.session.active_buffer().to_string(), "ghi\n");
    assert_eq!(state.private_register, "abc def ");
    assert_eq!(state.active_cursor_pos(), Pos::new(0, 0));

    let mut state = state_with_text(path.to_path_buf(), "abc def ghi\n");
    let id = state.session.active_id();
    state
        .views
        .get_mut(&id)
        .expect("missing view")
        .cursor
        .cursor = Pos::new(0, 0);
    state.apply_input(
        InputAction::OperateTarget {
            operator: TextObjectOperator::Change,
            target: OperatorTarget::Motion {
                motion: Motion::FindChar('g'),
                count: 1,
            },
        },
        80,
        24,
    );

    assert_eq!(state.session.active_buffer().to_string(), "hi\n");
    assert_eq!(state.private_register, "abc def g");
    assert_eq!(state.mode, EditorMode::Insert);
    assert_eq!(state.active_cursor_pos(), Pos::new(0, 0));
}

#[test]
fn slash_regex_search_handles_unicode_multiline_anchors_and_invalid_patterns() {
    let (mut state, _path) = scratch_state("é12 é34\nab\ncd\n[");
    for (pattern, expected) in [
        (r"é\d+", vec![(0, 0, 0, 3), (0, 4, 0, 7)]),
        (r"ab\ncd", vec![(1, 0, 2, 2)]),
        (
            r"^",
            vec![(0, 0, 0, 0), (1, 0, 1, 0), (2, 0, 2, 0), (3, 0, 3, 0)],
        ),
        (r"(?i)AB|CD", vec![(1, 0, 1, 2), (2, 0, 2, 2)]),
        (r"\[", vec![(3, 0, 3, 1)]),
    ] {
        state.apply_input(InputAction::EnterSearch, 80, 24);
        for character in pattern.chars() {
            state.apply_input(InputAction::SearchChar(character), 80, 24);
        }
        state.poll_search_preview(state.search_preview_due.unwrap());
        assert_eq!(state.search_error(), None, "{pattern}");
        let matches = &state.search_state.as_ref().unwrap().matches;
        assert_eq!(
            matches
                .iter()
                .map(|matched| (
                    matched.start.line,
                    matched.start.col,
                    matched.end.line,
                    matched.end.col
                ))
                .collect::<Vec<_>>(),
            expected,
            "{pattern}"
        );
        let highlights = state.active_search_highlight_ranges(0, 4);
        assert!(highlights.values().any(|line| line.active.is_some()));
        if pattern == r"ab\ncd" {
            assert_eq!(highlights[&1].active, Some(0..2));
            assert_eq!(highlights[&2].active, Some(0..2));
        }
        state.apply_input(InputAction::SearchEnter, 80, 24);
        assert!(
            state
                .active_search_highlight_ranges(0, 4)
                .values()
                .all(|line| line.active.is_none())
        );
    }
    state.apply_input(InputAction::EnterSearch, 80, 24);
    state.apply_input(InputAction::SearchChar('['), 80, 24);
    state.poll_search_preview(state.search_preview_due.unwrap());
    assert!(state.search_error().is_some());
    state.apply_input(InputAction::SearchEnter, 80, 24);
    assert_eq!(state.mode, EditorMode::Search);
    state.apply_input(InputAction::SearchBackspace, 80, 24);
    assert_eq!(state.search_error(), None);
    state.apply_input(InputAction::SearchCancel, 80, 24);
    state.remember_motion_search(Motion::FindChar('['), 1);
    assert_eq!(state.search_error(), None);
    assert_eq!(state.search_match_position().1, 1);
}

#[test]
fn slash_search_previews_centred_matches_and_restores_cancelled_searches() {
    let path = temp_file_path("live_search");
    let text = (0..90)
        .map(|line| {
            if matches!(line, 30 | 60) {
                "hit\n"
            } else {
                "row\n"
            }
        })
        .collect::<String>();
    let mut state = state_with_text(path.clone(), &text);
    let buffer_id = state.session.active_id();
    state.views.get_mut(&buffer_id).unwrap().cursor.cursor = Pos::new(8, 0);
    state.apply_input(InputAction::EnterSearch, 80, 24);
    for character in "hit".chars() {
        state.apply_input(InputAction::SearchChar(character), 80, 24);
    }
    state.poll_search_preview(state.search_preview_due.unwrap());
    assert_eq!(state.search_match_position(), (1, 2));
    assert_eq!(state.active_cursor_pos(), Pos::new(30, 0));
    assert_eq!(state.views[&buffer_id].cursor.scroll_y_lines, 19);
    assert_eq!(state.active_search_highlight_ranges(0, 90).len(), 2);
    state.apply_input(InputAction::RepeatSearch { forward: true }, 80, 24);
    assert_eq!(state.search_match_position(), (2, 2));
    assert_eq!(state.active_cursor_pos(), Pos::new(60, 0));
    assert_eq!(state.views[&buffer_id].cursor.scroll_y_lines, 49);
    state.apply_input(InputAction::SearchEnter, 80, 24);
    assert_eq!(state.active_cursor_pos(), Pos::new(60, 0));

    state.apply_input(InputAction::EnterSearch, 80, 24);
    state.apply_input(InputAction::SearchChar('x'), 80, 24);
    assert_eq!(state.search_match_position(), (0, 0));
    state.apply_input(InputAction::SearchBackspace, 80, 24);
    assert!(state.active_search_highlight_ranges(0, 90).is_empty());
    for character in "row".chars() {
        state.apply_input(InputAction::SearchChar(character), 80, 24);
    }
    state.poll_search_preview(state.search_preview_due.unwrap());
    assert_ne!(state.active_cursor_pos(), Pos::new(60, 0));
    state.apply_input(InputAction::SearchCancel, 80, 24);
    assert_eq!(state.search_match_position(), (2, 2));
    assert_eq!(state.active_cursor_pos(), Pos::new(60, 0));
    assert_eq!(state.views[&buffer_id].cursor.scroll_y_lines, 49);
    let _ = fs::remove_file(path);
}

#[test]
fn slash_search_caches_matches_and_ctrl_n_ctrl_p_repeat_them() {
    let (mut state, _path) = scratch_state("alpha beta alpha gamma alpha\n");
    let id = state.session.active_id();
    state
        .views
        .get_mut(&id)
        .expect("missing view")
        .cursor
        .cursor = Pos::new(0, 1);

    state.apply_input(InputAction::EnterSearch, 80, 24);
    for ch in "alpha".chars() {
        state.apply_input(InputAction::SearchChar(ch), 80, 24);
    }
    state.apply_input(InputAction::SearchEnter, 80, 24);

    assert_eq!(state.mode, EditorMode::Normal);
    assert_eq!(state.active_cursor_pos(), Pos::new(0, 11));
    assert_eq!(
        state
            .active_search_highlight_ranges(0, 1)
            .get(&0)
            .map(|highlights| highlights.ranges.clone()),
        Some(vec![0..5, 11..16, 23..28])
    );

    state.apply_input(InputAction::RepeatSearch { forward: true }, 80, 24);
    assert_eq!(state.active_cursor_pos(), Pos::new(0, 23));

    state.apply_input(InputAction::RepeatSearch { forward: false }, 80, 24);
    assert_eq!(state.active_cursor_pos(), Pos::new(0, 11));

    state.apply_input(InputAction::RepeatSearch { forward: true }, 80, 24);
    assert_eq!(state.active_cursor_pos(), Pos::new(0, 23));
    state.apply_input(InputAction::RepeatSearch { forward: true }, 80, 24);
    assert_eq!(state.active_cursor_pos(), Pos::new(0, 0));
}

#[test]
fn hidden_search_matches_refresh_only_when_a_command_needs_them() {
    let (mut state, _path) = scratch_state("alpha beta\nbeta\n");
    state.apply_input(InputAction::EnterSearch, 80, 24);
    for ch in "alpha".chars() {
        state.apply_input(InputAction::SearchChar(ch), 80, 24);
    }
    state.apply_input(InputAction::SearchEnter, 80, 24);
    state.apply_input(InputAction::ClearSearch, 80, 24);

    let _ = state
        .session
        .active_buffer_mut()
        .insert(Pos::new(1, 0), "alpha ");
    state.invalidate_active_render_caches();
    assert!(state.active_search_highlight_ranges(0, 2).is_empty());
    assert!(state.search_state.as_ref().unwrap().dirty);

    let id = state.session.active_id();
    state
        .views
        .get_mut(&id)
        .expect("missing view")
        .cursor
        .cursor = Pos::new(0, 1);
    state.apply_input(InputAction::RepeatSearch { forward: true }, 80, 24);
    assert_eq!(state.active_cursor_pos(), Pos::new(1, 0));
    assert!(!state.search_state.as_ref().unwrap().dirty);
    assert_eq!(
        state
            .active_search_highlight_ranges(0, 2)
            .get(&1)
            .map(|highlights| (highlights.ranges.len(), highlights.ranges[0].clone())),
        Some((1, 0..5))
    );
}

#[test]
fn till_char_search_repeat_tracks_the_actual_matched_character() {
    let (mut state, _path) = scratch_state("aabac\n");
    let id = state.session.active_id();
    state
        .views
        .get_mut(&id)
        .expect("missing view")
        .cursor
        .cursor = Pos::new(0, 0);

    state.apply_input(
        InputAction::Motion {
            motion: Motion::TillChar('a'),
            count: 1,
        },
        80,
        24,
    );
    assert_eq!(state.active_cursor_pos(), Pos::new(0, 0));

    state.apply_input(InputAction::RepeatSearch { forward: true }, 80, 24);
    assert_eq!(state.active_cursor_pos(), Pos::new(0, 2));
}

#[test]
fn repeat_search_reports_when_no_other_instances_exist() {
    let (mut state, _path) = scratch_state("alpha beta gamma\n");

    state.apply_input(InputAction::EnterSearch, 80, 24);
    for ch in "beta".chars() {
        state.apply_input(InputAction::SearchChar(ch), 80, 24);
    }
    state.apply_input(InputAction::SearchEnter, 80, 24);

    assert_eq!(state.active_cursor_pos(), Pos::new(0, 6));
    state.apply_input(InputAction::RepeatSearch { forward: true }, 80, 24);
    assert_eq!(
        state.status_msg.as_deref(),
        Some("no other pattern instances")
    );
    assert_eq!(state.active_cursor_pos(), Pos::new(0, 6));
}

#[test]
fn search_reports_match_count_in_status_message() {
    let (mut state, _path) = scratch_state("test alpha\ntest beta\ngamma test\n");

    state.apply_input(InputAction::EnterSearch, 80, 24);
    for ch in "test".chars() {
        state.apply_input(InputAction::SearchChar(ch), 80, 24);
    }
    state.apply_input(InputAction::SearchEnter, 80, 24);

    assert_eq!(state.active_cursor_pos(), Pos::new(0, 0));
    assert_eq!(state.status_msg.as_deref(), Some("3 instances of 'test'"));
}

#[test]
fn manual_motion_and_escape_hide_search_highlights_but_keep_cached_query() {
    let (mut state, _path) = scratch_state("alpha beta alpha gamma alpha\n");
    let id = state.session.active_id();
    state
        .views
        .get_mut(&id)
        .expect("missing view")
        .cursor
        .cursor = Pos::new(0, 1);

    state.apply_input(InputAction::EnterSearch, 80, 24);
    for ch in "alpha".chars() {
        state.apply_input(InputAction::SearchChar(ch), 80, 24);
    }
    state.apply_input(InputAction::SearchEnter, 80, 24);

    assert_eq!(state.active_cursor_pos(), Pos::new(0, 11));
    assert!(state.active_search_highlight_ranges(0, 1).contains_key(&0));

    state.apply_input(
        InputAction::Motion {
            motion: Motion::Left,
            count: 10,
        },
        80,
        24,
    );
    assert_eq!(state.active_cursor_pos(), Pos::new(0, 1));
    assert!(state.active_search_highlight_ranges(0, 1).is_empty());

    state.apply_input(InputAction::RepeatSearch { forward: true }, 80, 24);
    assert_eq!(state.active_cursor_pos(), Pos::new(0, 11));
    assert!(state.active_search_highlight_ranges(0, 1).contains_key(&0));

    state.apply_input(InputAction::ClearSearch, 80, 24);
    assert!(state.active_search_highlight_ranges(0, 1).is_empty());
}

#[test]
fn insert_mode_repeated_same_line_paste_keeps_cursor_and_horizontal_scroll_in_sync() {
    let (mut state, _path) = scratch_state("");
    let chunk = "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789abcdefgh";

    state.apply_input(InputAction::SetMode(EditorMode::Insert), 80, 24);
    state.apply_input(InputAction::Paste(chunk.to_string()), 80, 24);
    state.apply_input(InputAction::Paste(chunk.to_string()), 80, 24);

    let id = state.session.active_id();
    let view = state.views.get(&id).expect("missing active view");
    let buffer = state.session.active_buffer();
    let spec = view.cursor.clone().cursor_spec(buffer, 80, 23);

    assert_eq!(
        state.session.active_buffer().to_string(),
        format!("{chunk}{chunk}")
    );
    assert_eq!(state.active_cursor_pos(), Pos::new(0, chunk.len() * 2));
    assert_eq!(view.cursor.scroll_x_cells, chunk.len() * 2 - 79);
    assert!(spec.visible);
    assert_eq!(spec.x, 79);
}

#[test]
fn exiting_insert_mode_after_tab_keeps_cursor_after_tab() {
    let (mut state, _path) = scratch_state("\talpha\n");
    let id = state.session.active_id();
    state
        .views
        .get_mut(&id)
        .expect("missing view")
        .cursor
        .cursor = Pos::new(0, 1);

    state.apply_input(InputAction::SetMode(EditorMode::Insert), 80, 24);
    state.apply_input(InputAction::SetMode(EditorMode::Normal), 80, 24);

    assert_eq!(state.active_cursor_pos(), Pos::new(0, 1));
}

#[test]
fn normal_mode_replace_char_replaces_tab_as_single_logical_character() {
    let (mut state, _path) = scratch_state("\tab\n");
    let id = state.session.active_id();
    state
        .views
        .get_mut(&id)
        .expect("missing view")
        .cursor
        .cursor = Pos::new(0, 0);

    state.apply_input(InputAction::ReplaceChar('x'), 80, 24);

    assert_eq!(state.session.active_buffer().to_string(), "xab\n");
    assert_eq!(state.active_cursor_pos(), Pos::new(0, 0));
    assert_eq!(state.mode, EditorMode::Normal);
}

#[test]
fn normal_mode_tilde_handles_counts_nonletters_and_case_expansion() {
    let cases = [
        ("single", "aBc\n", 1, "ABc\n", Pos::new(0, 1), true),
        ("counted", "a-Bc\n", 4, "A-bC\n", Pos::new(0, 3), true),
        ("nonletter", "-a\n", 1, "-a\n", Pos::new(0, 1), false),
        ("multicodepoint", "ßa\n", 1, "SSa\n", Pos::new(0, 2), true),
    ];

    for (case_name, initial_text, count, expected_text, expected_cursor, expected_dirty) in cases {
        let path = temp_file_path(&format!("toggle_case_{case_name}"));
        let mut state = state_with_text(path.clone(), initial_text);

        state.apply_input(InputAction::ToggleCase { count }, 80, 24);

        assert_eq!(
            state.session.active_buffer().to_string(),
            expected_text,
            "{case_name}"
        );
        assert_eq!(state.active_cursor_pos(), expected_cursor, "{case_name}");
        assert_eq!(state.mode, EditorMode::Normal, "{case_name}");
        assert_eq!(
            state.session.active_meta().dirty,
            expected_dirty,
            "{case_name}"
        );

        let _ = fs::remove_file(path);
    }
}
#[test]
fn visual_block_tilde_toggles_rectangular_selection() {
    let (mut state, _path) = scratch_state("abC\nDeF\n");

    state.apply_input(InputAction::SetMode(EditorMode::VisualBlock), 80, 24);
    state.apply_input(
        InputAction::Motion {
            motion: Motion::Down,
            count: 1,
        },
        80,
        24,
    );
    state.apply_input(
        InputAction::Motion {
            motion: Motion::Right,
            count: 1,
        },
        80,
        24,
    );
    state.apply_input(InputAction::ToggleCase { count: 1 }, 80, 24);

    assert_eq!(state.session.active_buffer().to_string(), "ABC\ndEF\n");
    assert_eq!(state.active_cursor_pos(), Pos::new(0, 0));
    assert_eq!(state.mode, EditorMode::Normal);
}

#[test]
fn visual_char_replace_replaces_entire_selection_and_normalizes_mode() {
    let (mut state, _path) = scratch_state("\tab\n");
    let id = state.session.active_id();
    state
        .views
        .get_mut(&id)
        .expect("missing view")
        .cursor
        .cursor = Pos::new(0, 0);

    state.apply_input(InputAction::SetMode(EditorMode::Visual), 80, 24);
    state.apply_input(
        InputAction::Motion {
            motion: Motion::Right,
            count: 1,
        },
        80,
        24,
    );
    state.apply_input(InputAction::ReplaceChar('x'), 80, 24);

    assert_eq!(state.session.active_buffer().to_string(), "xxb\n");
    assert_eq!(state.active_cursor_pos(), Pos::new(0, 0));
    assert_eq!(state.mode, EditorMode::Normal);
}

#[test]
fn visual_block_replace_preserves_block_shape_when_replacing_tabs() {
    let (mut state, _path) = scratch_state("\tab\n\tcd\n");
    let id = state.session.active_id();
    state
        .views
        .get_mut(&id)
        .expect("missing view")
        .cursor
        .cursor = Pos::new(0, 0);

    state.apply_input(InputAction::SetMode(EditorMode::VisualBlock), 80, 24);
    state.apply_input(
        InputAction::Motion {
            motion: Motion::Down,
            count: 1,
        },
        80,
        24,
    );
    state.apply_input(
        InputAction::Motion {
            motion: Motion::Right,
            count: 1,
        },
        80,
        24,
    );
    state.apply_input(InputAction::ReplaceChar('x'), 80, 24);

    assert_eq!(state.session.active_buffer().to_string(), "xxb\nxxd\n");
    assert_eq!(state.active_cursor_pos(), Pos::new(0, 0));
    assert_eq!(state.mode, EditorMode::Normal);
}

#[test]
fn visual_line_replace_preserves_line_structure() {
    let (mut state, _path) = scratch_state("ab\ncde\n");
    let id = state.session.active_id();
    state
        .views
        .get_mut(&id)
        .expect("missing view")
        .cursor
        .cursor = Pos::new(0, 0);

    state.apply_input(InputAction::SetMode(EditorMode::VisualLine), 80, 24);
    state.apply_input(
        InputAction::Motion {
            motion: Motion::Down,
            count: 1,
        },
        80,
        24,
    );
    state.apply_input(InputAction::ReplaceChar('x'), 80, 24);

    assert_eq!(state.session.active_buffer().to_string(), "xx\nxxx\n");
    assert_eq!(state.active_cursor_pos(), Pos::new(0, 0));
    assert_eq!(state.mode, EditorMode::Normal);
}

#[test]
fn visual_wrapping_preserves_text_and_undoes_in_one_step() {
    let cases = [
        (
            EditorMode::Visual,
            "aé🙂z\n",
            Pos::new(0, 2),
            Pos::new(0, 1),
            "a[é🙂]z\n",
            Pos::new(0, 1),
        ),
        (
            EditorMode::Visual,
            "abc\ndef\nghi\n",
            Pos::new(0, 1),
            Pos::new(1, 1),
            "a[bc\nde]f\nghi\n",
            Pos::new(0, 1),
        ),
        (
            EditorMode::Visual,
            "abc",
            Pos::new(0, 2),
            Pos::new(0, 2),
            "ab[c]",
            Pos::new(0, 2),
        ),
        (
            EditorMode::Visual,
            "",
            Pos::zero(),
            Pos::zero(),
            "[]",
            Pos::zero(),
        ),
        (
            EditorMode::VisualLine,
            "ab\ncde\nnext\n",
            Pos::new(1, 2),
            Pos::new(0, 1),
            "[ab\ncde]\nnext\n",
            Pos::zero(),
        ),
        (
            EditorMode::VisualLine,
            "ab\ncde",
            Pos::new(0, 1),
            Pos::new(1, 2),
            "[ab\ncde]",
            Pos::zero(),
        ),
        (
            EditorMode::VisualBlock,
            "ab\ncde\n",
            Pos::new(0, 0),
            Pos::new(1, 1),
            "[ab]\n[cd]e\n",
            Pos::zero(),
        ),
        (
            EditorMode::VisualBlock,
            "a\té🙂z\nx\n\nbcd\n",
            Pos::new(3, 2),
            Pos::new(0, 1),
            "a[\té]🙂z\nx\n\nb[cd]\n",
            Pos::new(0, 1),
        ),
    ];

    for (mode, original, anchor, cursor, wrapped, expected_cursor) in cases {
        let (mut state, _path) = scratch_state(original);
        let active_id = state.session.active_id();
        state.private_register = "keep register".to_string();
        state.apply_input(InputAction::SetMode(mode), 80, 24);
        let view = state.views.get_mut(&active_id).unwrap();
        view.visual_anchor = Some(anchor);
        view.cursor.cursor = cursor;

        for key in [' ', ']'] {
            let action = crate::input::map_event_with_state(
                &mut state.input,
                mode,
                &minui::prelude::input::Event::Character(key),
            );
            state.apply_input(action, 80, 24);
        }

        assert_eq!(
            state.session.active_buffer().to_string(),
            wrapped,
            "{mode:?}"
        );
        assert_eq!(state.active_cursor_pos(), expected_cursor);
        assert_eq!(state.mode, EditorMode::Normal);
        assert!(state.active_visual_selection().is_none());
        assert_eq!(state.private_register, "keep register");
        assert!(state.session.active_meta().dirty);
        assert_eq!(undo_history_of(&state, active_id).undo_len(), 1);

        state.apply_input(InputAction::Undo, 80, 24);
        assert_eq!(state.session.active_buffer().to_string(), original);
        assert!(!state.session.active_meta().dirty);
        state.apply_input(InputAction::Redo, 80, 24);
        assert_eq!(state.session.active_buffer().to_string(), wrapped);
    }
}

#[test]
fn comment_toggle_uses_file_syntax_and_undoes_as_one_edit() {
    use std::collections::BTreeMap;

    let cases = [
        (
            EditorMode::Normal,
            "rs",
            "  run();\nnext();\n",
            0,
            Some("  // run();\nnext();\n"),
        ),
        (
            EditorMode::Normal,
            "css",
            "p { color: red; }\n",
            0,
            Some("/* p { color: red; } */\n"),
        ),
        (
            EditorMode::Visual,
            "rs",
            "  café();\r\n\tstep();\r\n\r\noutside\r\n",
            2,
            Some("  // café();\r\n\t// step();\r\n\r\noutside\r\n"),
        ),
        (
            EditorMode::VisualLine,
            "py",
            "    # keep\n    run()\n",
            1,
            Some("    # # keep\n    # run()\n"),
        ),
        (
            EditorMode::VisualBlock,
            "lua",
            "  run()\n    next()\n",
            1,
            Some("  -- run()\n    -- next()\n"),
        ),
        (
            EditorMode::Visual,
            "css",
            "  p {\n    color: red;\n  }\noutside\n",
            2,
            Some("  /* p {\n    color: red;\n  } */\noutside\n"),
        ),
        (
            EditorMode::VisualLine,
            "html",
            "  <div>\n    text\n",
            1,
            Some("  <!-- <div>\n    text -->\n"),
        ),
        (
            EditorMode::VisualBlock,
            "sql",
            "SELECT value;\nFROM data;\n",
            1,
            Some("-- SELECT value;\n-- FROM data;\n"),
        ),
        (
            EditorMode::VisualLine,
            "sh",
            "echo hello\n",
            0,
            Some("# echo hello\n"),
        ),
        (
            EditorMode::Visual,
            "jsonc",
            "{\"value\": 1}\n",
            0,
            Some("// {\"value\": 1}\n"),
        ),
        (EditorMode::Visual, "json", "{\"value\": 1}\n", 0, None),
    ];
    for (mode, extension, original, end_line, commented) in cases {
        let path = temp_file_path("visual_comment_toggle").with_extension(extension);
        let mut state = state_with_text(path.clone(), original);
        let active_id = state.session.active_id();
        state.private_register = "keep register".to_string();
        state.input.configure(',', &BTreeMap::new()).unwrap();
        for expected in commented.into_iter().chain(std::iter::once(original)) {
            state.apply_input(InputAction::SetMode(mode), 80, 24);
            state.with_active_buffer_view_mut(|_, view| {
                view.visual_anchor = (mode != EditorMode::Normal).then_some(Pos::new(end_line, 0));
                view.cursor.cursor = Pos::zero();
            });
            let keys = if mode == EditorMode::Normal {
                "gcc"
            } else {
                "gc"
            };
            for key in keys.chars() {
                let action = crate::input::map_event_with_state(
                    &mut state.input,
                    mode,
                    &minui::prelude::input::Event::Character(key),
                );
                state.apply_input(action, 80, 24);
            }
            assert_eq!(
                state.session.active_buffer().to_string(),
                expected,
                "{extension}"
            );
            assert_eq!(state.private_register, "keep register");
            if commented.is_none() {
                assert!(state.active_visual_selection().is_some());
                assert_eq!(undo_history_of(&state, active_id).undo_len(), 0);
                assert_eq!(
                    state.status_msg.as_deref(),
                    Some("comment syntax unavailable for this file")
                );
                continue;
            }
            assert_eq!(state.mode, EditorMode::Normal);
            assert!(state.active_visual_selection().is_none());
            if expected != original {
                assert_eq!(undo_history_of(&state, active_id).undo_len(), 1);
                state.apply_input(InputAction::Undo, 80, 24);
                assert_eq!(state.session.active_buffer().to_string(), original);
                state.apply_input(InputAction::Redo, 80, 24);
                assert_eq!(state.session.active_buffer().to_string(), expected);
            }
        }
        assert!(!state.session.active_meta().dirty);
        let _ = fs::remove_file(path);
    }
}

#[test]
fn paired_comment_toggle_uncomments_lines_and_rejects_unsafe_ranges() {
    for (extension, keys, original, expected) in [
        ("css", "Vjgc", "/* a */\n/* b */\n", "a\nb\n"),
        (
            "css",
            "V2jgc",
            "\t/* café */ \r\n \r\n  /* β */\t\r\n",
            "\tcafé \r\n \r\n  β\t\r\n",
        ),
        (
            "html",
            "Vjgc",
            "  <!-- <p>one</p> -->\n\t<!-- <p>two</p> -->\n",
            "  <p>one</p>\n\t<p>two</p>\n",
        ),
        ("css", "Vjgc", "/* a /*\nb */\n", "/* a /*\nb */\n"),
        ("css", "Vjgc", "/* a */\nb */\n", "/* a */\nb */\n"),
        ("css", "Vjgc", "/* a */\nb\n", "/* a */\nb\n"),
        (
            "css",
            "Vjgc",
            "a { content: \"*/\"; }\nb {}\n",
            "a { content: \"*/\"; }\nb {}\n",
        ),
    ] {
        let path = temp_file_path("paired_comment_toggle").with_extension(extension);
        let mut state = state_with_text(path.clone(), original);
        let active_id = state.session.active_id();
        apply_keys(&mut state, keys);
        assert_eq!(state.session.active_buffer().to_string(), expected);
        if expected == original {
            assert!(!state.session.active_meta().dirty);
            assert_eq!(undo_history_of(&state, active_id).undo_len(), 0);
            assert!(state.active_visual_selection().is_some());
            assert_eq!(
                state.status_msg.as_deref(),
                Some("cannot toggle comments safely: selection contains comment delimiters")
            );
        } else {
            assert_eq!(state.mode, EditorMode::Normal);
            assert_eq!(undo_history_of(&state, active_id).undo_len(), 1);
            apply_keys(&mut state, "u");
            assert_eq!(state.session.active_buffer().to_string(), original);
            state.apply_input(InputAction::Redo, 80, 24);
            assert_eq!(state.session.active_buffer().to_string(), expected);
        }
        let _ = fs::remove_file(path);
    }
}

#[test]
fn replay_dot_repeats_comment_toggle() {
    for (initial_keys, repeat_keys, commented, repeated) in [
        (
            "Vjgc",
            "2j0.",
            "// one();\n// two();\nthree();\nfour();\n",
            "// one();\n// two();\n// three();\n// four();\n",
        ),
        (
            "gcc",
            "j0.",
            "// one();\ntwo();\nthree();\nfour();\n",
            "// one();\n// two();\nthree();\nfour();\n",
        ),
    ] {
        let path = temp_file_path("dot_comment").with_extension("rs");
        let mut state = state_with_text(path.clone(), "one();\ntwo();\nthree();\nfour();\n");
        apply_keys(&mut state, initial_keys);
        assert_eq!(state.session.active_buffer().to_string(), commented);
        apply_keys(&mut state, repeat_keys);
        assert_eq!(state.session.active_buffer().to_string(), repeated);
        apply_keys(&mut state, "u");
        assert_eq!(state.session.active_buffer().to_string(), commented);
        let _ = fs::remove_file(path);
    }
}

#[test]
fn undo_redo_feedback_fades_locally_and_clears_on_edits_or_no_op() {
    use std::collections::BTreeMap;
    let _guard = global_test_state_lock().lock().unwrap();
    let style = crate::ui::UiStyle::default();
    let render = |state: &mut EditorState| {
        let highlight = state.one_shot_highlight();
        let mut window = crate::tests::TestWindow::new(40, 8);
        crate::view::fill_background(&mut window, 40, 8, style.editor_text).unwrap();
        crate::view::buffer::draw_buffer_snapshot_for_id(
            state,
            &style,
            state.session.active_id(),
            crate::view::buffer::BufferDrawOptions {
                width: 40,
                height: 8,
                has_line_numbers: false,
                colors: style.editor_text,
            },
            &mut window,
            crate::view::buffer::BufferHighlights {
                visual_selection: None,
                one_shot_highlight: highlight,
                search_highlights: &BTreeMap::new(),
                diagnostic_lines: &BTreeMap::new(),
                snippet_placeholders: &BTreeMap::new(),
            },
        )
        .unwrap();
        window
    };
    for (before, after, row, column) in [
        ("abc", "abXc", 0, 2),
        ("abc", "ac", 0, 1),
        ("abc", "ab", 0, 2),
        ("", "xy", 0, 0),
        ("a\nb\nc", "a\nnew\nb\nc", 1, 0),
        ("aé界b", "a🙂b", 0, 1),
    ] {
        let mut state = EditorState::new(EditorSession::open_initial_unnamed().unwrap());
        *state.session.active_buffer_mut() = TextBuffer::from_text(before);
        let checkpoint = state.capture_active_undo_checkpoint();
        *state.session.active_buffer_mut() = TextBuffer::from_text(after);
        state.record_active_undo_if_changed(checkpoint);
        for (action, expected) in [(InputAction::Undo, before), (InputAction::Redo, after)] {
            state.apply_input(action, 40, 8);
            assert_eq!(state.session.active_buffer().to_string(), expected);
            let highlight = state.one_shot_highlight.take().unwrap();
            assert_eq!(highlight.kind, HighlightKind::UndoRedo);
            let baseline = render(&mut state);
            state.one_shot_highlight = Some(highlight);
            let peak = render(&mut state);
            let peak_colors = peak.styles[row][column].colors.unwrap();
            let baseline_colors = baseline.styles[row][column].colors.unwrap();
            assert_ne!(
                peak_colors.bg, baseline_colors.bg,
                "{before:?} -> {after:?}, {expected:?}, {:?}",
                highlight.selection
            );
            assert_eq!(peak_colors.fg, baseline_colors.fg);
            assert_eq!(peak.styles[0][30], baseline.styles[0][30]);
            state.advance_one_shot_highlight(highlight.started_at + highlight.duration / 2);
            let halfway = render(&mut state);
            assert_ne!(
                halfway.styles[row][column].colors.unwrap().bg,
                peak_colors.bg
            );
            state.advance_one_shot_highlight(highlight.started_at + highlight.duration);
            assert_eq!(render(&mut state).styles, baseline.styles);
        }
        state.apply_input(InputAction::Redo, 40, 8);
        assert!(state.one_shot_highlight().is_none());
        state.apply_input(InputAction::Undo, 40, 8);
        state.apply_input(InputAction::Paste("!".into()), 40, 8);
        assert!(state.one_shot_highlight().is_none());
        for animations in ["enabled = false", "undo_redo_highlight_ms = 0"] {
            state.configure_animations(toml::from_str(animations).unwrap());
            state.apply_input(InputAction::Undo, 40, 8);
            assert!(state.one_shot_highlight().is_none());
            state.apply_input(InputAction::Redo, 40, 8);
            assert!(state.one_shot_highlight().is_none());
        }
    }
}

#[test]
fn normal_mode_u_undoes_and_ctrl_r_redoes_last_edit() {
    let (mut state, _path) = scratch_state("hello");

    state.apply_input(InputAction::Paste(" world".to_string()), 80, 24);
    assert_eq!(state.session.active_buffer().to_string(), " worldhello");

    state.apply_input(InputAction::Undo, 80, 24);
    assert_eq!(state.session.active_buffer().to_string(), "hello");

    state.apply_input(InputAction::Redo, 80, 24);
    assert_eq!(state.session.active_buffer().to_string(), " worldhello");
}

#[test]
fn undo_and_redo_survive_reopening_a_saved_file() {
    let (mut state, path) = scratch_state("hello\n");

    state.apply_input(InputAction::Paste("A".to_string()), 80, 24);
    assert_eq!(state.session.active_buffer().to_string(), "Ahello\n");
    state.apply_input(InputAction::Undo, 80, 24);
    state.apply_input(InputAction::Paste("B".to_string()), 80, 24);
    assert_eq!(state.session.active_buffer().to_string(), "Bhello\n");
    run_command(&mut state, "w");
    drop(state);

    let session = EditorSession::open_initial_file(&path).expect("failed to reopen session");
    let mut reopened = EditorState::new(session);
    let active_id = reopened.session.active_id();
    assert_eq!(undo_history_of(&reopened, active_id).undo_len(), 1);
    assert_eq!(
        undo_history_of(&reopened, active_id).tree_entries().len(),
        3
    );

    reopened.apply_input(InputAction::Undo, 80, 24);
    assert_eq!(reopened.session.active_buffer().to_string(), "hello\n");
    reopened.apply_input(InputAction::Redo, 80, 24);
    assert_eq!(reopened.session.active_buffer().to_string(), "Bhello\n");

    let _ = crate::storage::remove_undo_history(&path);
}

#[test]
fn persisted_undo_history_is_ignored_when_disk_content_changes() {
    let (mut state, path) = scratch_state("hello\n");
    state.apply_input(InputAction::Paste("A".to_string()), 80, 24);
    run_command(&mut state, "w");
    drop(state);

    fs::write(&path, "external\n").expect("failed to replace file");
    let session = EditorSession::open_initial_file(&path).expect("failed to reopen session");
    let mut reopened = EditorState::new(session);
    reopened.apply_input(InputAction::Undo, 80, 24);

    assert_eq!(reopened.session.active_buffer().to_string(), "external\n");
    assert_eq!(reopened.status_msg.as_deref(), Some("nothing to undo"));

    let _ = crate::storage::remove_undo_history(&path);
}

#[test]
fn redo_stack_is_cleared_after_new_edit_post_undo() {
    let (mut state, _path) = scratch_state("hello");

    state.apply_input(InputAction::Paste("A".to_string()), 80, 24);
    assert_eq!(state.session.active_buffer().to_string(), "Ahello");

    state.apply_input(InputAction::Undo, 80, 24);
    assert_eq!(state.session.active_buffer().to_string(), "hello");

    state.apply_input(InputAction::Paste("B".to_string()), 80, 24);
    assert_eq!(state.session.active_buffer().to_string(), "Bhello");

    state.apply_input(InputAction::Redo, 80, 24);
    assert_eq!(state.session.active_buffer().to_string(), "Bhello");
}

#[test]
fn reload_from_disk_clears_stale_undo_history() {
    let (mut state, path) = scratch_state("hello");

    state.apply_input(InputAction::Paste("A".to_string()), 80, 24);
    let active_id = state.session.active_id();
    assert_eq!(undo_history_of(&state, active_id).undo_len(), 1);

    fs::write(&path, "disk").expect("failed to update test file");
    run_command(&mut state, "reload");

    assert_eq!(state.session.active_buffer().to_string(), "disk");
    assert_eq!(undo_history_of(&state, active_id).undo_len(), 0);

    state.apply_input(InputAction::Undo, 80, 24);
    assert_eq!(state.session.active_buffer().to_string(), "disk");
}

#[test]
fn external_reload_is_an_undoable_change_that_keeps_history_and_marks() {
    let (mut state, path) = scratch_state("first\nsecond\n");
    state.apply_input(InputAction::Paste("A".to_string()), 80, 24);
    run_command(&mut state, "w");
    state
        .session
        .active_buffer_mut()
        .set_mark('m', Pos::new(1, 3));

    // Another program (git checkout, a formatter) rewrites the clean file.
    fs::write(&path, "Afirst\nsecond\nthird\n").expect("failed to update test file");
    state.update_background(state.next_external_file_check_at);

    let buffer = state.session.active_buffer();
    assert_eq!(buffer.to_string(), "Afirst\nsecond\nthird\n");
    assert_eq!(buffer.mark('m'), Some(Pos::new(1, 3)));
    assert!(!state.session.active_meta().dirty);

    state.apply_input(InputAction::Undo, 80, 24);
    assert_eq!(
        state.session.active_buffer().to_string(),
        "Afirst\nsecond\n"
    );
    assert!(state.session.active_meta().dirty);
    state.apply_input(InputAction::Undo, 80, 24);
    assert_eq!(state.session.active_buffer().to_string(), "first\nsecond\n");
    state.apply_input(InputAction::Redo, 80, 24);
    state.apply_input(InputAction::Redo, 80, 24);
    assert_eq!(
        state.session.active_buffer().to_string(),
        "Afirst\nsecond\nthird\n"
    );
    assert!(!state.session.active_meta().dirty);
}

#[test]
fn insert_mode_typing_is_coalesced_into_single_undo_step() {
    let (mut state, _path) = scratch_state("hello");

    state.apply_input(InputAction::EnterInsert(InsertKind::Insert), 80, 24);
    state.apply_input(InputAction::InsertChar('a'), 80, 24);
    state.apply_input(InputAction::InsertChar('b'), 80, 24);
    state.apply_input(InputAction::InsertChar('c'), 80, 24);
    let active_id = state.session.active_id();
    assert_eq!(undo_history_of(&state, active_id).undo_len(), 0);
    state.apply_input(InputAction::SetMode(EditorMode::Normal), 80, 24);
    assert_eq!(state.session.active_buffer().to_string(), "abchello");
    let history = undo_history_of(&state, active_id);
    assert_eq!(history.undo_len(), 1);
    let record = history.last_undo_record().expect("missing undo record");
    assert_eq!(record.diff.deleted, "");
    assert_eq!(record.diff.inserted, "abc");

    state.apply_input(InputAction::Undo, 80, 24);
    assert_eq!(state.session.active_buffer().to_string(), "hello");

    state.apply_input(InputAction::Redo, 80, 24);
    assert_eq!(state.session.active_buffer().to_string(), "abchello");
}

#[test]
fn insert_mode_escape_does_not_snapshot_clean_buffer() {
    let (mut state, _path) = scratch_state("hello");

    state.apply_input(InputAction::EnterInsert(InsertKind::Insert), 80, 24);
    state.apply_input(InputAction::InsertChar('a'), 80, 24);
    state.apply_input(InputAction::Backspace, 80, 24);
    state.apply_input(InputAction::SetMode(EditorMode::Normal), 80, 24);

    let active_id = state.session.active_id();
    assert_eq!(state.session.active_buffer().to_string(), "hello");
    assert_eq!(undo_history_of(&state, active_id).undo_len(), 0);
}

#[test]
fn separate_insert_sessions_at_same_cursor_remain_separate_undo_steps() {
    let (mut state, _path) = scratch_state("hello");

    state.apply_input(InputAction::EnterInsert(InsertKind::Insert), 80, 24);
    state.apply_input(InputAction::InsertChar('a'), 80, 24);
    state.apply_input(InputAction::SetMode(EditorMode::Normal), 80, 24);

    let active_id = state.session.active_id();
    state
        .views
        .get_mut(&active_id)
        .expect("missing view")
        .cursor
        .cursor = Pos::new(0, 0);

    state.apply_input(InputAction::EnterInsert(InsertKind::Insert), 80, 24);
    state.apply_input(InputAction::InsertChar('b'), 80, 24);
    state.apply_input(InputAction::SetMode(EditorMode::Normal), 80, 24);

    let history = undo_history_of(&state, active_id);
    assert_eq!(history.undo_len(), 2);
    assert_eq!(state.session.active_buffer().to_string(), "bahello");

    state.apply_input(InputAction::Undo, 80, 24);
    assert_eq!(state.session.active_buffer().to_string(), "ahello");

    state.apply_input(InputAction::Undo, 80, 24);
    assert_eq!(state.session.active_buffer().to_string(), "hello");
}

#[test]
fn undo_tree_rows_are_newest_first_and_selectable_past_first_change() {
    let (mut state, _path) = scratch_state("");

    state.apply_input(InputAction::Paste("a".to_string()), 80, 24);
    state.apply_input(InputAction::Paste("b".to_string()), 80, 24);
    state.apply_input(InputAction::Paste("c".to_string()), 80, 24);
    let source_id = state.session.active_id();

    run_command(&mut state, "undo-tree");

    let tree = state.undo_tree.as_ref().expect("missing undo tree");
    let tree_buffer_id = tree.buffer_id;
    let diff_buffer_id = tree.diff_buffer_id;
    assert_eq!(
        tree.display_rows
            .iter()
            .filter_map(|row| *row)
            .collect::<Vec<_>>(),
        vec![3, 2, 1, 0]
    );
    let tree_text = state
        .session
        .buffer(tree_buffer_id)
        .expect("missing undo tree buffer")
        .to_string();
    let lines = tree_text.lines().collect::<Vec<_>>();
    assert!(lines[0].contains("●  3"));
    assert!(lines[0].contains("●"));
    assert!(lines[1].contains("2"));
    assert!(lines[2].contains("1"));
    assert!(lines[3].contains("original"));
    let diff_text = state
        .session
        .buffer(diff_buffer_id)
        .expect("missing undo tree diff buffer")
        .to_string();
    assert!(diff_text.starts_with("Change 3\nBefore · line 1\n"));
    assert!(diff_text.contains("After · line 1\n"));

    state.apply_input(
        InputAction::Motion {
            motion: Motion::Down,
            count: 2,
        },
        80,
        24,
    );
    assert_eq!(
        state
            .undo_tree
            .as_ref()
            .expect("missing undo tree")
            .selected_node,
        1
    );
    let tree = state.undo_tree.as_ref().expect("missing undo tree");
    let tree_text = state
        .session
        .buffer(tree_buffer_id)
        .expect("missing undo tree buffer")
        .to_string();
    assert!(tree_text.contains("●  3"));
    assert!(!tree_text.contains("●  1"));
    let tree_pane = state
        .panes()
        .iter()
        .find(|pane| pane.id == tree.pane_id)
        .expect("missing undo tree pane");
    assert_eq!(tree_pane.view.cursor.cursor.line, 2);
    state.apply_input(InputAction::SurfaceOpenSelected, 80, 24);

    assert_eq!(state.session.buffer(source_id).unwrap().to_string(), "a");
    assert_eq!(state.session.active_id(), tree_buffer_id);
    let tree_text = state
        .session
        .buffer(tree_buffer_id)
        .expect("missing undo tree buffer")
        .to_string();
    assert!(tree_text.contains("●  1"));
    assert_eq!(
        state
            .undo_tree
            .as_ref()
            .expect("missing undo tree")
            .display_rows
            .iter()
            .filter_map(|row| *row)
            .collect::<Vec<_>>(),
        vec![3, 2, 1, 0]
    );
}

#[test]
fn undo_tree_surface_ignores_editor_mutations() {
    let (mut state, _path) = scratch_state("");

    state.apply_input(InputAction::Paste("a".to_string()), 80, 24);
    state.apply_input(InputAction::Paste("b".to_string()), 80, 24);
    run_command(&mut state, "undo-tree");

    let tree_buffer_id = state
        .undo_tree
        .as_ref()
        .expect("missing undo tree")
        .buffer_id;
    let before = state
        .session
        .buffer(tree_buffer_id)
        .expect("missing undo tree buffer")
        .to_string();

    state.apply_input(InputAction::EnterInsert(InsertKind::Insert), 80, 24);
    assert_eq!(state.mode, EditorMode::Normal);
    state.apply_input(InputAction::InsertChar('x'), 80, 24);
    state.apply_input(InputAction::Paste("boom".to_string()), 80, 24);
    state.apply_input(InputAction::Undo, 80, 24);

    let after = state
        .session
        .buffer(tree_buffer_id)
        .expect("missing undo tree buffer")
        .to_string();
    assert_eq!(after, before);
    assert_eq!(state.mode, EditorMode::Normal);
}

#[test]
fn undo_tree_restore_then_edit_creates_branch_without_losing_future_nodes() {
    let (mut state, path) = scratch_state("");

    state.apply_input(InputAction::Paste("a".to_string()), 80, 24);
    state.apply_input(InputAction::Paste("b".to_string()), 80, 24);
    state.apply_input(InputAction::Paste("c".to_string()), 80, 24);
    let source_id = state.session.active_id();

    run_command(&mut state, "undo-tree");
    state.apply_input(
        InputAction::Motion {
            motion: Motion::Down,
            count: 2,
        },
        80,
        24,
    );
    state.apply_input(InputAction::SurfaceOpenSelected, 80, 24);
    assert_eq!(state.session.buffer(source_id).unwrap().to_string(), "a");

    let source_pane_id = state
        .panes
        .iter()
        .find(|pane| pane.buffer_id == source_id)
        .expect("missing source pane")
        .id;
    let _ = state.activate_pane(source_pane_id);
    state.apply_input(InputAction::Paste("d".to_string()), 80, 24);

    let entries = state
        .views
        .get(&source_id)
        .expect("missing source view")
        .undo_history
        .tree_entries();
    let restored_node = entries
        .iter()
        .find(|entry| entry.id == 1)
        .expect("missing restored node");
    assert_eq!(restored_node.child_count, 2);
    assert!(entries.iter().any(|entry| entry.id == 3));
    assert!(entries.iter().any(|entry| entry.id == 4));
    assert_eq!(fs::read_to_string(&path).expect("missing fixture"), "");
}

#[test]
fn undo_tree_navigation_moves_back_up_across_connector_rows() {
    let (mut state, _path) = scratch_state("");

    state.apply_input(InputAction::Paste("a".to_string()), 80, 24);
    state.apply_input(InputAction::Paste("b".to_string()), 80, 24);
    state.apply_input(InputAction::Paste("c".to_string()), 80, 24);
    state.apply_input(InputAction::Undo, 80, 24);
    state.apply_input(InputAction::Paste("d".to_string()), 80, 24);

    run_command(&mut state, "undo-tree");

    assert_eq!(
        state
            .undo_tree
            .as_ref()
            .expect("missing undo tree")
            .selected_node,
        4
    );
    state.apply_input(
        InputAction::Motion {
            motion: Motion::Down,
            count: 2,
        },
        80,
        24,
    );
    assert_eq!(
        state
            .undo_tree
            .as_ref()
            .expect("missing undo tree")
            .selected_node,
        2
    );

    state.apply_input(
        InputAction::Motion {
            motion: Motion::Up,
            count: 1,
        },
        80,
        24,
    );
    assert_eq!(
        state
            .undo_tree
            .as_ref()
            .expect("missing undo tree")
            .selected_node,
        3
    );

    state.apply_input(
        InputAction::Motion {
            motion: Motion::Left,
            count: 1,
        },
        80,
        24,
    );
    assert_eq!(
        state
            .undo_tree
            .as_ref()
            .expect("missing undo tree")
            .selected_node,
        2
    );

    state.apply_input(
        InputAction::Motion {
            motion: Motion::Right,
            count: 1,
        },
        80,
        24,
    );
    assert_eq!(
        state
            .undo_tree
            .as_ref()
            .expect("missing undo tree")
            .selected_node,
        4
    );
}

#[test]
fn undo_tree_selection_tracks_source_history_changes() {
    let (mut state, _path) = scratch_state("");

    state.apply_input(InputAction::Paste("a".to_string()), 80, 24);
    state.apply_input(InputAction::Paste("b".to_string()), 80, 24);
    let source_id = state.session.active_id();

    run_command(&mut state, "undo-tree");
    assert_eq!(
        state
            .undo_tree
            .as_ref()
            .expect("missing undo tree")
            .selected_node,
        2
    );
    state.apply_input(
        InputAction::Motion {
            motion: Motion::Down,
            count: 2,
        },
        80,
        24,
    );
    assert_eq!(
        state
            .undo_tree
            .as_ref()
            .expect("missing undo tree")
            .selected_node,
        0
    );

    let source_pane_id = state
        .panes
        .iter()
        .find(|pane| pane.buffer_id == source_id)
        .expect("missing source pane")
        .id;
    let _ = state.activate_pane(source_pane_id);
    state.apply_input(InputAction::Undo, 80, 24);
    let current = state
        .views
        .get(&source_id)
        .expect("missing source view")
        .undo_history
        .current();

    assert_eq!(
        state
            .undo_tree
            .as_ref()
            .expect("missing undo tree")
            .selected_node,
        current
    );
    assert_eq!(current, 1);
    let tree_buffer_id = state
        .undo_tree
        .as_ref()
        .expect("missing undo tree")
        .buffer_id;
    let tree_text = state
        .session
        .buffer(tree_buffer_id)
        .expect("missing undo tree buffer")
        .to_string();
    assert!(tree_text.contains("●  1"));
}

#[test]
fn undo_tree_panes_resize_and_remember_width_for_the_session() {
    let (mut state, _path) = scratch_state("a");
    state.set_editor_area_size(100, 20);

    run_command(&mut state, "undo-tree");

    let tree = state.undo_tree.as_ref().expect("missing undo tree");
    let tree_pane_id = tree.pane_id;
    let preview_pane_id = tree.diff_pane_id;
    let pane = state
        .panes()
        .iter()
        .find(|pane| pane.id == tree.pane_id)
        .expect("missing undo tree pane");
    assert!(!pane.options.has_line_numbers);
    assert!(pane.options.resizable);
    let diff_pane = state
        .panes()
        .iter()
        .find(|pane| pane.id == tree.diff_pane_id)
        .expect("missing undo tree diff pane");
    assert!(!diff_pane.options.has_line_numbers);
    assert!(diff_pane.options.resizable);
    assert!(!diff_pane.options.accessible);

    let rects = state.pane_rects(100, 20);
    let tree_rect = rects
        .iter()
        .find(|rect| rect.pane_id == tree.pane_id)
        .expect("missing undo tree rect");
    assert_eq!(tree_rect.width, 32);

    let diff_rect = rects
        .iter()
        .find(|rect| rect.pane_id == tree.diff_pane_id)
        .expect("missing undo tree diff rect");
    assert_eq!(diff_rect.height, 8);

    for key in [minui::KeyKind::Right, minui::KeyKind::Up] {
        crate::event_loop::handle_editor_event(
            &mut state,
            &mut None,
            minui::Event::KeyWithModifiers(minui::KeyWithModifiers {
                key,
                mods: minui::KeyModifiers::ctrl(),
            }),
        );
    }
    let rects = state.pane_rects(100, 20);
    let tree_rect = rects
        .iter()
        .find(|rect| rect.pane_id == tree_pane_id)
        .unwrap();
    let preview_rect = rects
        .iter()
        .find(|rect| rect.pane_id == preview_pane_id)
        .unwrap();
    assert_eq!((tree_rect.width, tree_rect.height), (33, 12));
    assert_eq!((preview_rect.width, preview_rect.height), (33, 7));

    run_command(&mut state, "undo-tree");
    assert!(state.undo_tree.is_none());
    run_command(&mut state, "undo-tree");
    let tree = state.undo_tree.as_ref().unwrap();
    let tree_pane_id = tree.pane_id;
    let preview_pane_id = tree.diff_pane_id;
    let rects = state.pane_rects(100, 20);
    let tree_rect = rects
        .iter()
        .find(|rect| rect.pane_id == tree_pane_id)
        .unwrap();
    let preview_rect = rects
        .iter()
        .find(|rect| rect.pane_id == preview_pane_id)
        .unwrap();
    assert_eq!(tree_rect.width, 33);
    assert_eq!(preview_rect.width, 33);

    state.configure_mouse(true, false, false, 3, 3);
    state.set_mouse_viewport(0, 0, 100, 21);
    for (start_x, start_y, end_x, end_y) in
        [(tree_rect.width, 0, 60, 0), (0, preview_rect.y - 1, 0, 6)]
    {
        for event in [
            minui::Event::MouseClick {
                x: start_x,
                y: start_y,
                button: minui::MouseButton::Left,
            },
            minui::Event::MouseDrag {
                x: end_x,
                y: end_y,
                button: minui::MouseButton::Left,
            },
            minui::Event::MouseRelease {
                x: end_x,
                y: end_y,
                button: minui::MouseButton::Left,
            },
        ] {
            crate::event_loop::handle_editor_event(&mut state, &mut None, event);
        }
    }
    let rects = state.pane_rects(100, 20);
    let tree_rect = rects
        .iter()
        .find(|rect| rect.pane_id == tree_pane_id)
        .unwrap();
    let preview_rect = rects
        .iter()
        .find(|rect| rect.pane_id == preview_pane_id)
        .unwrap();
    assert_eq!((tree_rect.width, tree_rect.height), (60, 6));
    assert_eq!((preview_rect.width, preview_rect.height), (60, 13));
    assert_eq!(state.active_pane_id(), tree_pane_id);

    for (area_width, expected_width) in [(100, 60), (50, 37), (100, 60)] {
        run_command(&mut state, "undo-tree");
        assert!(state.undo_tree.is_none());
        state.set_editor_area_size(area_width, 20);
        run_command(&mut state, "undo-tree");
        let tree = state.undo_tree.as_ref().unwrap();
        for pane_id in [tree.pane_id, tree.diff_pane_id] {
            let rect = state
                .pane_rects(area_width as u16, 20)
                .into_iter()
                .find(|rect| rect.pane_id == pane_id)
                .unwrap();
            assert_eq!(rect.width, expected_width);
        }
    }
}

#[test]
fn pane_resizing_preserves_nested_neighbours_and_fixed_panes() {
    let directory = tempfile::tempdir().unwrap();
    let mut state = state_with_text(directory.path().join("resize.txt"), "alpha");
    state.set_editor_area_size(121, 31);
    let original = state.active_pane_id();
    state.split_active_pane(SplitAxis::Vertical);
    state.split_active_pane(SplitAxis::Horizontal);
    let lower = state.active_pane_id();
    state.resize_active_pane(SplitDirection::Right);
    state.resize_active_pane(SplitDirection::Up);
    let rects = state.pane_rects(121, 31);
    let active = rects.iter().find(|rect| rect.pane_id == lower).unwrap();
    assert_eq!(
        (active.x, active.width, active.y, active.height),
        (60, 61, 15, 16)
    );
    assert_eq!(
        rects
            .iter()
            .find(|rect| rect.pane_id == original)
            .unwrap()
            .width,
        59
    );
    state.focus_split(SplitDirection::Up);
    state.resize_active_pane(SplitDirection::Up);
    assert_eq!(
        state
            .pane_rects(121, 31)
            .iter()
            .find(|rect| rect.pane_id == lower)
            .unwrap()
            .height,
        15
    );

    state.activate_pane(original);
    state.split_active_pane(SplitAxis::Vertical);
    let outer = state.resize_target_at(59, 0).unwrap();
    state.drag_pane_resize(&outer, 0, 0);
    let rects = state.pane_rects(121, 31);
    assert_eq!(
        rects
            .iter()
            .find(|rect| rect.pane_id == original)
            .unwrap()
            .width,
        12
    );
    assert!(
        rects
            .iter()
            .all(|rect| rect.width >= 12 && rect.height >= 3)
    );
    state.drag_pane_resize(&outer, 120, 0);
    let rects = state.pane_rects(121, 31);
    assert_eq!(
        rects
            .iter()
            .find(|rect| rect.pane_id == lower)
            .unwrap()
            .width,
        12
    );

    state
        .panes
        .iter_mut()
        .find(|pane| pane.id == original)
        .unwrap()
        .options
        .resizable = false;
    assert!(state.resize_target_at(108, 0).is_none());
    state.activate_pane(lower);
    state.resize_active_pane(SplitDirection::Right);
    assert_eq!(
        state
            .pane_rects(121, 31)
            .iter()
            .find(|rect| rect.pane_id == lower)
            .unwrap()
            .width,
        12
    );
    for (width, height) in [(50, 12), (3, 2), (0, 0)] {
        assert!(state.pane_rects(width, height).iter().all(|rect| {
            (rect.width == 0 || rect.x + rect.width <= width)
                && (rect.height == 0 || rect.y + rect.height <= height)
        }));
    }
}

#[test]
fn pane_focus_crossfades_and_reverses_from_current_brightness() {
    let (mut state, _path) = scratch_state("alpha");
    state.animations.focus_fade_ms = 420;
    let duration = Duration::from_millis(420);
    let original = state.active_pane_id();
    state.split_active_pane(SplitAxis::Vertical);
    let other = state.active_pane_id();
    let started = state.pane_focus_transition.as_ref().unwrap().started_at;
    for (elapsed, expected) in [(Duration::ZERO, 0.0), (duration / 2, 0.5)] {
        assert_eq!(
            state.pane_focus_dimming(original, started + elapsed),
            expected
        );
        assert_eq!(
            state.pane_focus_dimming(other, started + elapsed),
            1.0 - expected
        );
    }

    state.pane_focus_transition.as_mut().unwrap().started_at = Instant::now() - duration / 2;
    state.focus_split(SplitDirection::Left);
    assert_eq!(state.active_pane_id(), original);
    let transition = state.pane_focus_transition.as_ref().unwrap();
    for &(pane, amount) in &transition.from {
        assert!((0.4..0.6).contains(&amount));
        assert_eq!(
            state.pane_focus_dimming(pane, transition.started_at),
            amount
        );
    }
    let expiry = transition.started_at + duration;
    state.take_redraw_request();
    state.update_background(expiry);
    assert!(state.pane_focus_transition.is_none());
    assert!(state.take_redraw_request());
    assert_eq!(state.pane_focus_dimming(original, expiry), 0.0);
    assert_eq!(state.pane_focus_dimming(other, expiry), 1.0);
    state.focus_split(SplitDirection::Left);
    assert!(state.pane_focus_transition.is_none());

    state.close_active_split();
    assert_eq!(state.active_pane_id(), other);
    let started = state.pane_focus_transition.as_ref().unwrap().started_at;
    for (elapsed, expected) in [(Duration::ZERO, 1.0), (duration / 2, 0.5), (duration, 0.0)] {
        assert_eq!(state.pane_focus_dimming(other, started + elapsed), expected);
    }
    state.split_active_pane(SplitAxis::Vertical);
    state.update_background(Instant::now() + duration);

    let directory = tempfile::tempdir().unwrap();
    state.terminal = crate::terminal::tests::configured_panel(directory.path());
    state.terminal.toggle(directory.path()).unwrap();
    for panes in [2, 1] {
        if panes == 1 {
            state.close_active_split();
            state.update_background(Instant::now() + duration);
        }
        let active = state.active_pane_id();
        for focused in [true, false] {
            state.terminal.set_focused(focused);
            let started = Instant::now();
            state.sync_focus(started);
            let midpoint = started + duration / 2;
            assert_eq!(state.pane_focus_dimming(active, midpoint), 0.5);
            assert_eq!(state.terminal_focus_dimming(midpoint), 0.5);
            // The sidebar recedes with the editor while the terminal has focus.
            assert_eq!(state.sidebar_dimming(midpoint), 0.5);
            for pane in state.panes().iter().filter(|pane| pane.id != active) {
                assert_eq!(state.pane_focus_dimming(pane.id, midpoint), 1.0);
            }
            let expiry = started + duration;
            state.update_background(expiry);
            assert_eq!(
                state.pane_focus_dimming(active, expiry),
                if focused { 1.0 } else { 0.0 }
            );
            assert_eq!(
                state.terminal_focus_dimming(expiry),
                if focused { 0.0 } else { 1.0 }
            );
            assert_eq!(
                state.sidebar_dimming(expiry),
                if focused { 1.0 } else { 0.0 }
            );
        }
    }
}

#[test]
fn popup_dimming_eases_and_reverses_without_restarting_between_popups() {
    let _guard = global_test_state_lock().lock().unwrap();
    for split in [false, true] {
        let mut state = EditorState::new(EditorSession::open_initial_unnamed().unwrap());
        state.animations.focus_fade_ms = 420;
        let duration = Duration::from_millis(420);
        if split {
            state.split_active_pane(SplitAxis::Vertical);
            state.update_background(Instant::now() + duration);
        }
        let active = state.active_pane_id();
        let started = Instant::now();
        state.mode = EditorMode::Search;
        state.sync_focus(started);
        assert!(state.pane_focus_transition.is_none());

        state.mode = EditorMode::Command;
        state.sync_focus(started);
        for (elapsed, expected) in [(Duration::ZERO, 0.0), (duration / 2, 0.5), (duration, 1.0)] {
            let now = started + elapsed;
            assert_eq!(state.pane_focus_dimming(active, now), expected);
            assert_eq!(state.popup_background_dimming(now), expected);
            assert_eq!(state.terminal_focus_dimming(now), 1.0);
            for pane in state.panes().iter().filter(|pane| pane.id != active) {
                assert_eq!(state.pane_focus_dimming(pane.id, now), 1.0);
            }
        }

        let midpoint = started + duration / 2;
        state.mode = EditorMode::Finder;
        state.sync_focus(midpoint);
        assert_eq!(
            state.pane_focus_transition.as_ref().unwrap().started_at,
            started
        );

        state.mode = EditorMode::Search;
        state.sync_focus(midpoint);
        assert_eq!(state.pane_focus_dimming(active, midpoint), 0.5);
        let reopened = midpoint + duration / 2;
        assert_eq!(state.pane_focus_dimming(active, reopened), 0.25);
        state.mode = EditorMode::Command;
        state.sync_focus(reopened);
        assert_eq!(state.pane_focus_dimming(active, reopened), 0.25);

        let closed = reopened + duration;
        state.update_background(closed);
        state.mode = EditorMode::Normal;
        state.sync_focus(closed);
        assert_eq!(state.pane_focus_dimming(active, closed), 1.0);
        assert_eq!(state.pane_focus_dimming(active, closed + duration / 2), 0.5);
        let expiry = closed + duration;
        state.take_redraw_request();
        state.update_background(expiry);
        assert!(state.pane_focus_transition.is_none());
        assert!(state.take_redraw_request());
        assert_eq!(state.pane_focus_dimming(active, expiry), 0.0);
        assert_eq!(state.popup_background_dimming(expiry), 0.0);
    }
}

#[test]
fn split_focus_skips_inaccessible_panes() {
    let (mut state, _path) = scratch_state("alpha");
    state.set_editor_area_size(80, 20);
    let original_pane = state.active_pane_id();

    state.split_active_pane(SplitAxis::Vertical);
    let active_after_split = state.active_pane_id();
    state
        .panes
        .iter_mut()
        .find(|pane| pane.id == original_pane)
        .expect("missing original pane")
        .options
        .accessible = false;

    state.focus_split(SplitDirection::Left);

    assert_eq!(state.active_pane_id(), active_after_split);
}

#[test]
fn insert_mode_pairing_handles_skip_and_backspace() {
    let cases = [
        (
            "pair",
            vec![InputAction::InsertChar('(')],
            "()",
            Pos::new(0, 1),
        ),
        (
            "skip_closer",
            vec![InputAction::InsertChar('('), InputAction::InsertChar('\t')],
            "()",
            Pos::new(0, 2),
        ),
        (
            "remove_pair",
            vec![InputAction::InsertChar('('), InputAction::Backspace],
            "",
            Pos::new(0, 0),
        ),
        (
            "remove_closer_only",
            vec![
                InputAction::InsertChar('('),
                InputAction::InsertChar('\t'),
                InputAction::Backspace,
            ],
            "(",
            Pos::new(0, 1),
        ),
    ];

    for (case_name, actions, expected_text, expected_cursor) in cases {
        let path = temp_file_path(&format!("insert_mode_pair_{case_name}"));
        let mut state = state_with_text(path.clone(), "");
        state.apply_input(InputAction::EnterInsert(InsertKind::Insert), 80, 24);

        for action in actions {
            state.apply_input(action, 80, 24);
        }

        assert_eq!(
            state.session.active_buffer().to_string(),
            expected_text,
            "{case_name}"
        );
        assert_eq!(state.active_cursor_pos(), expected_cursor, "{case_name}");

        let _ = fs::remove_file(path);
    }
}
#[test]
fn closing_delimiters_blink_the_matching_opener() {
    let _guard = global_test_state_lock().lock().unwrap();
    for (text, cursor, character, expected) in [
        ("()", Pos::new(0, 1), ')', Some(Pos::zero())),
        ("[]", Pos::new(0, 1), '\t', Some(Pos::zero())),
        ("{\nvalue", Pos::new(1, 5), '}', Some(Pos::zero())),
        ("\t界(foo)", Pos::new(0, 6), ')', Some(Pos::new(0, 2))),
        ("\"text\"", Pos::new(0, 5), '"', Some(Pos::zero())),
        ("`x`", Pos::new(0, 2), '`', Some(Pos::zero())),
        ("orphan", Pos::new(0, 6), ')', None),
        ("\\(", Pos::new(0, 2), ')', None),
        ("(", Pos::new(0, 1), 'x', None),
        ("\"", Pos::new(0, 1), '"', None),
    ] {
        let mut state = EditorState::new(EditorSession::open_initial_unnamed().unwrap());
        *state.session.active_buffer_mut() = TextBuffer::from_text(text);
        state.with_active_buffer_view_mut(|_, view| view.cursor.cursor = cursor);
        state.mode = EditorMode::Insert;
        state.apply_input(InputAction::InsertChar(character), 80, 24);
        assert_eq!(
            state.active_cursor_pos(),
            Pos::new(cursor.line, cursor.col + 1)
        );
        let highlight = state.one_shot_highlight();
        assert_eq!(
            highlight.map(|highlight| (highlight.kind, highlight.selection)),
            expected.map(|opening| (HighlightKind::Delimiter, Selection::empty(opening))),
            "{text:?}, {character:?}"
        );
        if highlight.is_some() {
            state.apply_input(InputAction::InsertChar('x'), 80, 24);
            assert!(state.one_shot_highlight().is_none());
        }
    }
}

#[test]
fn insert_mode_soft_tabs_follow_stops_and_backspace_as_a_unit() {
    let cases = [
        (
            "empty",
            "",
            Pos::new(0, 0),
            vec![InputAction::InsertChar('\t')],
            "    ",
            Pos::new(0, 4),
        ),
        (
            "next_stop",
            "ab",
            Pos::new(0, 2),
            vec![InputAction::InsertChar('\t')],
            "ab  ",
            Pos::new(0, 4),
        ),
        (
            "backspace",
            "",
            Pos::new(0, 0),
            vec![InputAction::InsertChar('\t'), InputAction::Backspace],
            "",
            Pos::new(0, 0),
        ),
    ];

    for (case_name, initial_text, initial_cursor, actions, expected_text, expected_cursor) in cases
    {
        let path = temp_file_path(&format!("insert_mode_soft_tab_{case_name}"));
        let mut state = state_with_text(path.clone(), initial_text);
        let buffer_id = state.session.active_id();
        state
            .views
            .get_mut(&buffer_id)
            .expect("missing view")
            .cursor
            .cursor = initial_cursor;
        state.apply_input(InputAction::EnterInsert(InsertKind::Insert), 80, 24);

        for action in actions {
            state.apply_input(action, 80, 24);
        }

        assert_eq!(
            state.session.active_buffer().to_string(),
            expected_text,
            "{case_name}"
        );
        assert_eq!(state.active_cursor_pos(), expected_cursor, "{case_name}");

        let _ = fs::remove_file(path);
    }
}
#[test]
fn insert_mode_typing_existing_quote_advances_cursor() {
    let (mut state, _path) = scratch_state("");

    state.apply_input(InputAction::EnterInsert(InsertKind::Insert), 80, 24);
    state.apply_input(InputAction::InsertChar('"'), 80, 24);
    state.apply_input(InputAction::InsertChar('"'), 80, 24);

    assert_eq!(state.session.active_buffer().to_string(), "\"\"");
    assert_eq!(state.active_cursor_pos(), Pos::new(0, 2));
}

#[test]
fn triple_backticks_pair_and_open_a_code_block() {
    for (prefix, language_name) in [("", ""), ("  ", "rust"), ("é ", "")] {
        let path = temp_file_path("triple_backticks").with_extension("md");
        let mut state = state_with_text(path.clone(), prefix);
        state.with_active_buffer_view_mut(|_, view| {
            view.cursor.cursor = Pos::new(0, prefix.chars().count());
        });
        state.mode = EditorMode::Insert;
        for (expected_ticks, cursor_offset) in [("``", 1), ("``", 2), ("``````", 3)] {
            state.apply_input(InputAction::InsertChar('`'), 80, 24);
            assert_eq!(
                state.session.active_buffer().to_string(),
                format!("{prefix}{expected_ticks}")
            );
            assert_eq!(
                state.active_cursor_pos(),
                Pos::new(0, prefix.chars().count() + cursor_offset)
            );
        }
        if prefix.trim().is_empty() {
            for character in language_name.chars() {
                state.apply_input(InputAction::InsertChar(character), 80, 24);
            }
            state.apply_input(InputAction::Enter, 80, 24);
            assert_eq!(
                state.session.active_buffer().to_string(),
                format!("{prefix}```{language_name}\n{prefix}\n{prefix}```")
            );
            assert_eq!(state.active_cursor_pos(), Pos::new(1, prefix.len()));
            state.with_active_buffer_view_mut(|_, view| {
                view.cursor.cursor = Pos::new(2, prefix.len());
            });
        }
        let paired = state.session.active_buffer().to_string();
        for _ in 0..3 {
            state.apply_input(InputAction::InsertChar('`'), 80, 24);
        }
        assert_eq!(state.session.active_buffer().to_string(), paired);
        state.apply_input(InputAction::SetMode(EditorMode::Normal), 80, 24);
        state.apply_input(InputAction::Undo, 80, 24);
        assert_eq!(state.session.active_buffer().to_string(), prefix);
        let _ = fs::remove_file(path);
    }
}

#[test]
fn normal_mode_cursor_clamps_to_line_content() {
    let cases = [
        ("nonempty", "abc\n", 5, Pos::new(0, 2)),
        ("empty", "", 1, Pos::new(0, 0)),
    ];

    for (case_name, initial_text, motion_count, expected_cursor) in cases {
        let path = temp_file_path(&format!("normal_mode_cursor_{case_name}"));
        let mut state = state_with_text(path.clone(), initial_text);

        for _ in 0..motion_count {
            state.apply_input(
                InputAction::Motion {
                    motion: Motion::Right,
                    count: 1,
                },
                80,
                24,
            );
        }

        assert_eq!(state.active_cursor_pos(), expected_cursor, "{case_name}");

        let _ = fs::remove_file(path);
    }
}
#[test]
fn switching_buffers_preserves_cursor_and_scroll_state() {
    let path_a = temp_file_path("switch_preserve_a");
    let path_b = temp_file_path("switch_preserve_b");
    let mut state = state_with_text(path_a.clone(), "aaaa\nbbbb\n");
    fs::write(&path_b, "cccc\ndddd\n").expect("failed to write test file");

    let id_a = state.session.active_id();
    {
        let view = state
            .views
            .get_mut(&id_a)
            .expect("missing view for buffer A");
        view.cursor.cursor = Pos::new(1, 2);
        view.cursor.scroll_x_cells = 4;
        view.cursor.scroll_y_lines = 1;
    }

    run_command(&mut state, &format!("e {}", path_b.display()));
    let id_b = state.session.active_id();

    {
        let view = state
            .views
            .get_mut(&id_b)
            .expect("missing view for buffer B");
        view.cursor.cursor = Pos::new(0, 3);
        view.cursor.scroll_x_cells = 7;
        view.cursor.scroll_y_lines = 0;
    }

    run_command(&mut state, "bp");

    assert_eq!(state.session.active_id(), id_a);
    let view_a = state.views.get(&id_a).expect("missing view for buffer A");
    assert_eq!(view_a.cursor.cursor, Pos::new(1, 2));
    assert_eq!(view_a.cursor.scroll_x_cells, 4);
    assert_eq!(view_a.cursor.scroll_y_lines, 1);

    let _ = fs::remove_file(path_a);
    let _ = fs::remove_file(path_b);
}

#[test]
fn command_q_does_not_quit_when_hidden_buffer_is_dirty() {
    let path_a = temp_file_path("q_hidden_dirty_a");
    let path_b = temp_file_path("q_hidden_dirty_b");
    let mut state = state_with_text(path_a.clone(), "aaa");
    fs::write(&path_b, "bbb").expect("failed to write test file");

    run_command(&mut state, &format!("e {}", path_b.display()));
    run_command(&mut state, "bp");
    state.apply_input(InputAction::Paste("x".to_string()), 80, 24);
    run_command(&mut state, "bn");

    run_command(&mut state, "q");

    assert!(!state.should_quit);
    let msg = state.status_msg.as_deref().expect("missing quit warning");
    let leaf_a = path_a
        .file_name()
        .and_then(|name| name.to_str())
        .expect("path should have a file name");
    assert!(msg.contains("unsaved changes in"));
    assert!(msg.contains(leaf_a));
    assert!(msg.contains("use :q! to quit"));

    let _ = fs::remove_file(path_a);
    let _ = fs::remove_file(path_b);
}

#[test]
fn command_w_writes_active_buffer_only() {
    let path_a = temp_file_path("write_active_a");
    let path_b = temp_file_path("write_active_b");
    let mut state = state_with_text(path_a.clone(), "alpha");
    fs::write(&path_b, "bravo").expect("failed to write test file");

    run_command(&mut state, &format!("e {}", path_b.display()));
    let id_b = state.session.active_id();

    state.apply_input(InputAction::Paste("Z".to_string()), 80, 24);
    assert!(state.session.meta(id_b).expect("missing meta").dirty);

    run_command(&mut state, "bp");
    run_command(&mut state, "w");

    assert!(state.session.meta(id_b).expect("missing meta").dirty);
    let on_disk_b = fs::read_to_string(&path_b).expect("failed to read file B");
    assert_eq!(on_disk_b, "bravo");

    let _ = fs::remove_file(path_a);
    let _ = fs::remove_file(path_b);
}

#[test]
fn write_all_saves_visible_and_hidden_buffers_without_changing_layout() {
    let _guard = global_test_state_lock().lock().unwrap();
    let directory = tempfile::tempdir().unwrap();
    let first = directory.path().join("first.txt");
    let second = directory.path().join("second.txt");
    let mut state = state_with_text(first.clone(), "first   \n");
    state.apply_input(InputAction::Paste("!".into()), 80, 24);
    fs::write(&second, "second   \n").unwrap();
    run_command(&mut state, &format!("vsplit {}", second.display()));
    state.apply_input(InputAction::Paste("!".into()), 80, 24);
    run_command(&mut state, "enew");
    run_command(&mut state, "zoom");
    run_command(&mut state, "about");
    let active = state.session.active_id();
    let pane = state.active_pane;
    let layout: Vec<_> = state
        .panes
        .iter()
        .map(|pane| (pane.id, pane.buffer_id, pane.view.cursor.cursor))
        .collect();
    let order: Vec<_> = state
        .session
        .summaries()
        .iter()
        .map(|buffer| buffer.id)
        .collect();

    run_command(&mut state, "qa");
    assert!(!state.should_quit);
    assert!(state.status_msg.as_deref().unwrap().contains("use :qa!"));
    assert!(state.about.is_some());
    run_command(&mut state, "wa unexpected.txt");
    assert_eq!(state.status_msg.as_deref(), Some("usage: wa"));
    assert_eq!(fs::read_to_string(&first).unwrap(), "first   \n");

    run_command(&mut state, "wall");
    assert_eq!(fs::read_to_string(&first).unwrap(), "!first\n");
    assert_eq!(fs::read_to_string(&second).unwrap(), "!second\n");
    assert!(!state.session.any_dirty());
    assert!(!state.should_quit);
    assert_eq!(state.status_msg.as_deref(), Some("written 2 buffers"));
    assert_eq!(state.session.active_id(), active);
    assert_eq!(state.active_pane, pane);
    assert!(state.pane_zoomed);
    assert_eq!(
        state
            .panes
            .iter()
            .map(|pane| (pane.id, pane.buffer_id, pane.view.cursor.cursor))
            .collect::<Vec<_>>(),
        layout
    );
    assert_eq!(
        state
            .session
            .summaries()
            .iter()
            .map(|buffer| buffer.id)
            .collect::<Vec<_>>(),
        order
    );
    run_command(&mut state, "wa");
    assert_eq!(
        state.status_msg.as_deref(),
        Some("no modified file buffers")
    );
    run_command(&mut state, "qall");
    assert!(state.should_quit);
    assert!(state.about.is_some());
}

#[test]
fn write_and_quit_all_keeps_failed_buffers_open_and_saves_the_others() {
    let _guard = global_test_state_lock().lock().unwrap();
    let directory = tempfile::tempdir().unwrap();
    let first = directory.path().join("first.txt");
    let conflict = directory.path().join("conflict.txt");
    let mut state = state_with_text(first.clone(), "first\n");
    state.apply_input(InputAction::Paste("!".into()), 80, 24);
    fs::write(&conflict, "conflict\n").unwrap();
    run_command(&mut state, &format!("e {}", conflict.display()));
    let conflicting_buffer = state.session.active_id();
    state.apply_input(InputAction::Paste("!".into()), 80, 24);
    state.session.active_meta_mut().external_changed = true;
    fs::write(&conflict, "external\n").unwrap();
    run_command(&mut state, "enew");
    let unnamed = state.session.active_id();
    state.apply_input(InputAction::Paste("unsaved".into()), 80, 24);

    run_command(&mut state, "wqa");
    assert!(!state.should_quit);
    assert_eq!(state.session.active_id(), unnamed);
    assert_eq!(state.panes[0].buffer_id, unnamed);
    assert!(state.session.active_meta().dirty);
    assert!(state.session.meta(conflicting_buffer).unwrap().dirty);
    assert_eq!(fs::read_to_string(&conflict).unwrap(), "external\n");
    assert_eq!(fs::read_to_string(&first).unwrap(), "!first\n");
    let message = state.status_msg.as_deref().unwrap();
    assert!(message.contains("no file name"));
    assert!(message.contains("conflict.txt"));
    assert!(message.contains("file changed on disk"));

    run_command(&mut state, "qall!");
    assert!(state.should_quit);
    state.should_quit = false;
    run_command(&mut state, "bd!");
    run_command(&mut state, &format!("b {}", conflicting_buffer.get()));
    run_command(&mut state, "e!");
    state.apply_input(InputAction::Paste("!".into()), 80, 24);
    run_command(&mut state, "wqall");
    assert!(state.should_quit);
    assert!(!state.session.any_dirty());
    assert_eq!(fs::read_to_string(&conflict).unwrap(), "e!xternal\n");
}

#[test]
fn buffer_commands_resolve_names_and_preserve_hidden_edits() {
    let _guard = global_test_state_lock().lock().unwrap();
    let directory = tempfile::tempdir().unwrap();
    let first = directory.path().join("first/notes α.md");
    let second = directory.path().join("second/notes α.md");
    fs::create_dir_all(first.parent().unwrap()).unwrap();
    fs::create_dir_all(second.parent().unwrap()).unwrap();
    let mut state = state_with_text(first.clone(), "alpha\nsecond\n");
    let source = state.session.active_id();
    state.apply_input(InputAction::Paste("!".into()), 80, 24);
    state.with_active_buffer_view_mut(|_, view| view.cursor.cursor = Pos::new(1, 2));
    fs::write(&second, "bravo").unwrap();
    run_command(&mut state, &format!("e {}", second.display()));
    let target = state.session.active_id();
    for argument in ["notes α.md", "notes", "999999", "missing"] {
        run_command(&mut state, &format!("b {argument}"));
        assert!(state.status_msg.is_some(), "{argument}");
        assert_eq!(state.session.active_id(), target);
    }
    for argument in [
        source.get().to_string(),
        format!("#{}", source.get()),
        first.display().to_string(),
        "first/notes".into(),
    ] {
        run_command(&mut state, &format!("buffer {argument}"));
        assert_eq!(state.session.active_id(), source);
        assert_eq!(state.active_cursor_pos(), Pos::new(1, 2));
    }
    enter_command_mode(&mut state);
    for character in "b notes".chars() {
        state.apply_input(InputAction::CommandChar(character), 80, 24);
    }
    assert_eq!(state.command_completion_suffix(), Some(" α.md"));
    state.apply_input(InputAction::CommandCancel, 80, 24);

    run_command(&mut state, "enew extra");
    assert_eq!(state.session.active_id(), source);
    run_command(&mut state, "enew");
    let unnamed = state.session.active_id();
    assert_ne!(unnamed, source);
    assert!(state.session.active_buffer().is_empty());
    assert!(state.session.active_meta().path.is_none());
    assert_eq!(state.active_cursor_pos(), Pos::zero());
    assert!(state.session.meta(source).unwrap().dirty);
    assert_eq!(
        state.session.buffer(source).unwrap().to_string(),
        "!alpha\nsecond\n"
    );
    run_command(&mut state, "split");
    run_command(&mut state, &format!("e {}", second.display()));
    assert!(state.session.buffer(unnamed).is_some());
    assert!(state.panes.iter().any(|pane| pane.buffer_id == unnamed));
    run_command(&mut state, &format!("bd {}", source.get()));
    assert!(state.status_msg.as_ref().unwrap().contains("unsaved"));
    assert!(state.session.buffer(source).is_some());
    run_command(&mut state, &format!("bdelete! {}", source.get()));
    assert!(state.session.buffer(source).is_none());
    assert_eq!(state.session.active_id(), target);
    assert_eq!(fs::read_to_string(first).unwrap(), "alpha\nsecond\n");
}

#[test]
fn buffer_deletion_closes_shared_panes_and_keeps_a_valid_last_pane() {
    let _guard = global_test_state_lock().lock().unwrap();
    let directory = tempfile::tempdir().unwrap();
    let first = directory.path().join("alpha.txt");
    let second = directory.path().join("bravo.txt");
    let mut state = state_with_text(first.clone(), "alpha");
    fs::write(&second, "bravo").unwrap();
    let source = state.session.active_id();
    run_command(&mut state, "split");
    run_command(&mut state, &format!("e {}", second.display()));
    let target = state.session.active_id();
    run_command(&mut state, "vsplit");
    run_command(&mut state, "zoom");
    run_command(&mut state, "bd");
    assert!(state.session.buffer(target).is_none());
    assert_eq!(state.panes.len(), 1);
    assert_eq!(state.session.active_id(), source);
    assert!(!state.pane_is_zoomed());
    assert!(
        state
            .panes
            .iter()
            .all(|pane| state.session.buffer(pane.buffer_id).is_some())
    );
    assert_eq!(fs::read_to_string(&second).unwrap(), "bravo");

    state.command_toggle_undo_tree();
    run_command(&mut state, &format!("bdel {}", source.get()));
    assert!(state.undo_tree.is_none());
    assert!(state.session.buffer(source).is_none());
    assert_eq!(state.panes.len(), 1);
    assert_eq!(state.session.summaries().len(), 1);
    assert!(state.session.active_buffer().is_empty());
    assert_eq!(state.panes[0].buffer_id, state.session.active_id());
    assert!(!state.should_quit);

    run_command(&mut state, "about");
    run_command(&mut state, "bd");
    assert!(state.about.is_none());
    assert_eq!(state.panes.len(), 1);
    run_command(&mut state, "bd");
    assert_eq!(state.session.summaries().len(), 1);
    assert_eq!(state.panes[0].buffer_id, state.session.active_id());
    assert!(!state.should_quit);
}

#[test]
fn command_ls_populates_multiline_status_summary() {
    let _guard = global_test_state_lock().lock().unwrap();
    let directory = tempfile::tempdir().unwrap();
    let path_a = directory.path().join("alpha.rs");
    let path_b = directory.path().join("bravo.md");
    let mut state = state_with_text(path_a, "alpha");
    let source = state.session.active_id();
    state.session.active_meta_mut().display_name = "alpha.rs".into();
    fs::write(&path_b, "bravo").unwrap();
    state.apply_input(InputAction::Paste("!".to_string()), 80, 24);
    run_command(&mut state, "split");
    run_command(&mut state, "ls");
    assert!(state.status_msg.as_ref().unwrap().contains("[1,2] +"));

    run_command(&mut state, &format!("e {}", path_b.display()));
    let target = state.session.active_id();
    state.session.active_meta_mut().display_name = "bravo.md".into();
    run_command(
        &mut state,
        &format!("e {}", directory.path().join("new.txt").display()),
    );
    let hidden = state.session.active_id();
    state.session.active_meta_mut().display_name = "new.txt".into();
    assert!(state.session.activate(target));
    state.session.active_meta_mut().external_changed = true;
    run_command(&mut state, "ls");
    let message = state.status_msg.as_deref().unwrap();
    assert!(message.starts_with("Buffers (3)\n"));
    for (buffer, details) in [
        (source, "[1] +"),
        (target, "[2] !"),
        (hidden, "[hidden] new file"),
    ] {
        let name = &state.session.meta(buffer).unwrap().display_name;
        assert!(message.contains(&format!("#{} {name} {details}", buffer.get())));
    }
    assert!(message.contains(&format!("> #{} ", target.get())));
    assert_eq!(message.lines().count(), 4);
    assert!(state.status_msg_line_styles.is_empty());

    run_command(&mut state, "vsplit");
    run_command(&mut state, "zoom");
    let pane_ids: Vec<_> = state
        .panes
        .iter()
        .map(|pane| (pane.id, pane.buffer_id))
        .collect();
    for icons_enabled in [false, true] {
        state.icons_enabled = icons_enabled;
        run_command(&mut state, "ls");
        let message = state.status_msg.as_deref().unwrap();
        let marker = if icons_enabled {
            crate::ui::icons::ZOOM
        } else {
            "^"
        };
        assert!(message.contains("[1] +"));
        assert!(message.contains(&format!("[2,3{marker}] !")));
        assert!(message.contains("[hidden] new file"));
        assert!(message.contains(&format!("> #{} ", target.get())));
        assert_eq!(message.lines().count(), 4);
        for summary in state.session.summaries() {
            let icon = if icons_enabled {
                format!(
                    "{} ",
                    crate::ui::icons::file_icon(summary.path.as_deref().unwrap())
                )
            } else {
                String::new()
            };
            assert!(message.contains(&format!(
                "#{} {icon}{}",
                summary.id.get(),
                summary.display_name
            )));
        }
        assert_eq!(state.session.active_id(), target);
        assert_eq!(
            state
                .panes
                .iter()
                .map(|pane| (pane.id, pane.buffer_id))
                .collect::<Vec<_>>(),
            pane_ids
        );
        assert_eq!(state.session.buffer(source).unwrap().to_string(), "!alpha");
        let mut window = crate::tests::TestWindow::new(80, 24);
        let style = crate::ui::UiStyle {
            icons_enabled,
            ..crate::ui::UiStyle::default()
        };
        let layout = crate::ui::draw_status_toast(&state, &style, &mut window)
            .unwrap()
            .unwrap();
        assert_eq!(layout.inner_h, 4, "one heading and one row per buffer");
        let rendered = (0..24)
            .map(|row| window.row_text(row))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(rendered.contains("bravo.md"));
        assert!(rendered.contains(&format!("[2,3{marker}] !")));
    }
    run_command(&mut state, "about");
    let panel = state.session.active_id();
    run_command(&mut state, "ls");
    assert!(state.status_msg.as_ref().unwrap().contains("[panel]"));
    assert!(state.panes.iter().all(|pane| pane.buffer_id != panel));
}

#[test]
fn command_edit_replaces_empty_startup_buffer() {
    with_global_test_state_lock(|| {
        let path = temp_file_path("edit_replaces_empty_startup");
        fs::write(&path, "alpha").expect("failed to write fixture");
        let session =
            EditorSession::open_initial_unnamed().expect("failed to open unnamed session");
        let placeholder_id = session.active_id();
        let mut state = EditorState::new(session);

        run_command(&mut state, &format!("e {}", path.display()));

        assert!(state.session.buffer(placeholder_id).is_none());
        assert_eq!(state.session.summaries().len(), 1);
        let expected_path = fs::canonicalize(&path).unwrap_or(path.clone());
        assert_eq!(
            state.session.active_meta().path.as_ref(),
            Some(&expected_path)
        );

        run_command(&mut state, "bn");
        assert_eq!(state.status_msg.as_deref(), Some("only one buffer"));

        let _ = fs::remove_file(path);
    });
}

#[test]
fn command_rain_captures_and_stop_clears_animation_state() {
    let (mut state, _path) = scratch_state("let rain = true;\n");

    run_command(&mut state, "rain");

    assert!(state.rain_is_active());
    assert!(state.rain_pending_start);
    assert!(state.rain_animation.is_none());
    assert_eq!(state.status_msg.as_deref(), Some("making it rain"));

    state.ensure_rain_animation(
        20,
        6,
        TextStyle::new(minui::Color::White, minui::Color::Black),
        &crate::ui::UiStyle::default(),
    );

    assert!(state.rain_animation.is_some());
    assert!(!state.rain_pending_start);

    state.stop_rain_animation();

    assert!(!state.rain_is_active());
    assert!(state.rain_animation.is_none());
    assert!(state.status_msg.is_none());
}

#[test]
fn command_perf_accepts_popup_spellings_and_rejects_other_arguments() {
    let (mut state, _path) = scratch_state("let perf = true;\n");

    assert!(state.perf_popup().is_none());
    run_command(&mut state, "perf");

    assert!(state.perf_popup().is_some());
    assert_eq!(state.mode, EditorMode::Normal);

    run_command(&mut state, "perf popup");

    assert!(state.perf_popup().is_none());

    run_command(&mut state, "perf corners");

    assert!(state.perf_popup().is_none());
    assert_eq!(state.status_msg.as_deref(), Some("usage: perf [popup]"));
}

#[test]
fn config_commands_request_runtime_actions() {
    let (mut state, _path) = scratch_state("theme preview\n");

    run_command(&mut state, "config");
    assert!(state.take_config_open_request());
    assert!(!state.take_config_open_request());

    enter_command_mode(&mut state);
    for character in "config re".chars() {
        state.apply_input(InputAction::CommandChar(character), 80, 24);
    }
    state.apply_input(InputAction::CommandMoveLeft, 80, 24);
    assert_eq!(state.command_completion_suffix(), Some("load"));
    state.apply_input(InputAction::CommandComplete, 80, 24);
    assert_eq!(state.command_line_cursor, state.command_line.len());
    state.apply_input(InputAction::CommandEnter, 80, 24);
    assert!(state.take_config_reload_request());
    assert!(!state.take_config_reload_request());

    run_command(&mut state, "config \t reload ");
    assert!(state.take_config_reload_request());

    run_command(&mut state, "config nope");
    assert_eq!(state.status_msg.as_deref(), Some("usage: config [reload]"));
    assert!(!state.take_config_reload_request());

    run_command(&mut state, "colorscheme vague");
    assert_eq!(state.take_colorscheme_request().as_deref(), Some("vague"));

    run_command(&mut state, "colorscheme");
    assert_eq!(state.take_colorscheme_request().as_deref(), Some(""));
}

#[test]
fn perf_popup_escape_dismisses_in_normal_mode() {
    let (mut state, _path) = scratch_state("let perf = true;\n");

    run_command(&mut state, "perf");

    assert!(state.dismiss_perf_popup());
    assert!(state.perf_popup().is_none());
}

#[test]
fn command_ls_status_survives_input_before_timeout() {
    let (mut state, _path) = scratch_state("alpha");

    run_command(&mut state, "ls");
    assert!(state.status_msg.is_some());

    state.apply_input(
        InputAction::Motion {
            motion: Motion::Right,
            count: 1,
        },
        80,
        24,
    );

    assert!(state.status_msg.is_some());
}

#[test]
fn command_write_confirms_success_until_expiry_or_another_edit() {
    let (mut state, path) = scratch_state("alpha");
    state.animations.save_confirmation_ms = 1000;
    state.animations.save_fade_ms = 400;
    let buffer_id = state.session.active_id();

    let before_save = Instant::now();
    run_command(&mut state, "w");
    let now = Instant::now();
    assert!(state.status_msg.is_none());
    assert!(state.save_confirmation_opacity(buffer_id, now).is_some());
    let expiry = state.save_confirmation.unwrap().expires_at;
    assert!(
        (before_save + Duration::from_millis(1000)..=Instant::now() + Duration::from_millis(1000))
            .contains(&expiry)
    );
    let halfway_through_fade = expiry - Duration::from_millis(200);
    assert_eq!(
        state.save_confirmation_opacity(buffer_id, halfway_through_fade),
        Some(0.5)
    );
    state.animations.save_fade_ms = 0;
    assert_eq!(
        state.save_confirmation_opacity(buffer_id, halfway_through_fade),
        Some(1.0)
    );
    state.take_redraw_request();
    assert!(state.next_wake_deadline(Instant::now()).unwrap() <= expiry);

    state.update_background(expiry);
    assert!(state.save_confirmation_opacity(buffer_id, now).is_none());
    assert!(state.take_redraw_request());

    run_command(&mut state, "w");
    state.apply_input(InputAction::Paste("!".into()), 80, 24);
    assert!(state.save_confirmation_opacity(buffer_id, now).is_none());
    state.apply_input(InputAction::Undo, 80, 24);
    assert!(state.save_confirmation_opacity(buffer_id, now).is_none());

    run_command(&mut state, "w");
    let other_id = state.session.open_unnamed_buffer();
    assert!(state.save_confirmation_opacity(other_id, now).is_none());
    state.session.activate(buffer_id);
    run_command(
        &mut state,
        &format!("w {}", path.parent().unwrap().display()),
    );
    assert!(state.save_confirmation_opacity(buffer_id, now).is_none());
    assert!(
        state
            .status_msg
            .as_deref()
            .unwrap()
            .starts_with("write failed:")
    );
}

#[test]
fn command_write_trims_trailing_whitespace_on_save() {
    let (mut state, path) = scratch_state("alpha  \nbeta\t \n gamma\t\t\n");

    run_command(&mut state, "w");

    assert_eq!(
        state.session.active_buffer().to_string(),
        "alpha\nbeta\n gamma\n"
    );
    assert_eq!(
        fs::read_to_string(&path).expect("failed to read saved file"),
        "alpha\nbeta\n gamma\n"
    );
}

#[test]
fn command_write_softens_leading_hard_tabs_without_external_formatter() {
    let (mut state, path) = scratch_state("alpha\tbeta\n\tgamma\n  \tdelta\n");

    run_command(&mut state, "w");

    assert_eq!(
        state.session.active_buffer().to_string(),
        "alpha\tbeta\n    gamma\n    delta\n"
    );
    assert_eq!(
        fs::read_to_string(&path).expect("failed to read saved file"),
        "alpha\tbeta\n    gamma\n    delta\n"
    );
}

#[test]
fn command_write_formats_python_with_ruff_and_converts_tabs_to_soft_tabs() {
    with_isolated_launch_env("write_formats_python", |root| {
        let bin_dir = root.join("bin");
        fs::create_dir_all(&bin_dir).expect("failed to create bin dir");
        let ruff_path = bin_dir.join("ruff");
        write_executable(
            &ruff_path,
            "#!/bin/sh
if [ \"$1\" = \"check\" ]; then
  exit 0
fi
if [ \"$1\" = \"format\" ]; then
  cat <<'EOF' > \"$2\"
def main():
\tprint('hi')
EOF
  exit 0
fi
exit 1
",
        );

        let path = root.join("example.py");
        fs::write(&path, "def main():\n    print('hi')\n").expect("failed to write file");
        let session = EditorSession::open_initial_file(&path).expect("failed to open session");
        let mut state = EditorState::new(session);

        with_path_prefix(&bin_dir, || run_command(&mut state, "w"));

        assert_eq!(
            state.session.active_buffer().to_string(),
            "def main():\n    print('hi')\n"
        );
        assert_eq!(
            fs::read_to_string(&path).expect("failed to read saved file"),
            "def main():\n    print('hi')\n"
        );
        assert!(state.save_confirmation.is_some());
    });
}

#[test]
fn command_write_formats_swift_and_reloads_the_buffer() {
    with_isolated_launch_env("write_swift_format", |root| {
        let bin_dir = root.join("bin");
        fs::create_dir_all(&bin_dir).unwrap();
        write_executable(
            &bin_dir.join("swift"),
            "#!/bin/sh\n[ \"$1\" = \"format\" ] && [ \"$2\" = \"format\" ] && [ \"$3\" = \"--in-place\" ] && [ \"$4\" = \"--no-color-diagnostics\" ] && [ \"$#\" -eq 5 ] || exit 1\nprintf 'let value = 42\\n' > \"$5\"\n",
        );
        let path = root.join("sample file.swift");
        fs::write(&path, "let value=42\n").unwrap();
        let session = EditorSession::open_initial_file(&path).unwrap();
        let mut state = EditorState::new(session);

        with_path_prefix(&bin_dir, || run_command(&mut state, "w"));

        assert_eq!(
            state.session.active_buffer().to_string(),
            "let value = 42\n"
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), "let value = 42\n");
        assert!(state.save_confirmation.is_some());
    });
}

#[test]
fn command_write_formats_zig_and_lints_even_when_formatting_fails() {
    with_isolated_launch_env("write_zig_format", |root| {
        let bin_dir = root.join("bin");
        fs::create_dir_all(&bin_dir).unwrap();
        write_executable(
            &bin_dir.join("zig"),
            "#!/bin/sh\n[ \"$1\" = \"fmt\" ] && [ \"$#\" -eq 2 ] || exit 1\nprintf 'const value = 42;\\n' > \"$2\"\n",
        );
        let path = root.join("sample file.zig");
        fs::write(&path, "const value=42;\n").unwrap();
        let session = EditorSession::open_initial_file(&path).unwrap();
        let mut state = EditorState::new(session);

        with_path_prefix(&bin_dir, || run_command(&mut state, "w"));

        assert_eq!(
            state.session.active_buffer().to_string(),
            "const value = 42;\n"
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), "const value = 42;\n");
        assert!(state.save_confirmation.is_some());

        let installed_tools = crate::storage::installed_tools_path();
        fs::create_dir_all(installed_tools.parent().unwrap()).unwrap();
        fs::write(&installed_tools, r#"[{"kind":"linter","id":"zig"}]"#).unwrap();
        fs::write(&path, "const value = ;\n").unwrap();
        write_executable(
            &bin_dir.join("zig"),
            "#!/bin/sh\ncase \"$1\" in\nfmt) echo 'syntax error' >&2; exit 1;;\nast-check)\n[ \"$2\" = \"--color\" ] && [ \"$3\" = \"off\" ] || exit 2\nprintf '%s:1:15: error: expected expression\\n' \"$4\" >&2\nexit 1;;\nesac\nexit 2\n",
        );
        let session = EditorSession::open_initial_file(&path).unwrap();
        let mut state = EditorState::new(session);
        with_path_prefix(&bin_dir, || {
            run_command(&mut state, "w");
            let deadline = Instant::now() + Duration::from_secs(2);
            while state
                .diagnostic_summary_for_buffer(state.session.active_id())
                .errors
                == 0
                && Instant::now() < deadline
            {
                state.poll_lsp();
                std::thread::sleep(Duration::from_millis(1));
            }
        });
        assert_eq!(
            state
                .diagnostic_summary_for_buffer(state.session.active_id())
                .errors,
            1
        );
        assert_eq!(
            state.session.active_buffer().to_string(),
            "const value = ;\n"
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), "const value = ;\n");
    });
}

#[test]
fn command_write_formatter_changes_keep_marks_between_them() {
    with_isolated_launch_env("write_format_marks", |root| {
        let bin_dir = root.join("bin");
        fs::create_dir_all(&bin_dir).expect("failed to create bin dir");
        write_executable(
            &bin_dir.join("ruff"),
            "#!/bin/sh
if [ \"$1\" = \"format\" ]; then
  printf 'a = 1\\nkeep()\\nb = 2\\n' > \"$2\"
fi
exit 0
",
        );
        let path = root.join("example.py");
        fs::write(&path, "a=1\nkeep()\nb=2\n").expect("failed to write file");
        let session = EditorSession::open_initial_file(&path).expect("failed to open session");
        let mut state = EditorState::new(session);
        state
            .session
            .active_buffer_mut()
            .set_mark('k', Pos::new(1, 3));

        with_path_prefix(&bin_dir, || run_command(&mut state, "w"));

        let buffer = state.session.active_buffer();
        assert_eq!(buffer.to_string(), "a = 1\nkeep()\nb = 2\n");
        assert_eq!(buffer.mark('k'), Some(Pos::new(1, 3)));
    });
}

#[test]
fn command_write_records_undo_when_the_post_format_save_fails() {
    with_isolated_launch_env("write_format_save_fails", |root| {
        let bin_dir = root.join("bin");
        let src_dir = root.join("src");
        fs::create_dir_all(&bin_dir).expect("failed to create bin dir");
        fs::create_dir_all(&src_dir).expect("failed to create src dir");
        // Format with trailing whitespace, then make the directory read-only so the
        // save after the whitespace pass cannot create its temporary file.
        write_executable(
            &bin_dir.join("ruff"),
            "#!/bin/sh
if [ \"$1\" = \"format\" ]; then
  printf 'x = 1   \\n' > \"$2\"
  chmod 555 \"$(dirname \"$2\")\"
fi
exit 0
",
        );
        let path = src_dir.join("example.py");
        fs::write(&path, "x=1\n").expect("failed to write file");
        let session = EditorSession::open_initial_file(&path).expect("failed to open session");
        let mut state = EditorState::new(session);

        with_path_prefix(&bin_dir, || run_command(&mut state, "w"));
        fs::set_permissions(&src_dir, fs::Permissions::from_mode(0o755)).unwrap();

        let status = state.status_msg.clone().unwrap_or_default();
        assert!(status.contains("format failed"), "{status}");
        assert_eq!(state.session.active_buffer().to_string(), "x = 1\n");
        // Undo must match the buffer, or later diffs would apply to the wrong text.
        state.apply_input(InputAction::Undo, 80, 24);
        assert_eq!(state.session.active_buffer().to_string(), "x=1\n");
    });
}

#[test]
fn command_write_formats_go_with_gofmt_and_keeps_its_tabs() {
    with_isolated_launch_env("write_formats_go", |root| {
        let bin_dir = root.join("bin");
        fs::create_dir_all(&bin_dir).expect("failed to create bin dir");
        let gofmt_path = bin_dir.join("gofmt");
        write_executable(
            &gofmt_path,
            "#!/bin/sh
cat <<'EOF' > \"$2\"
package main

func main() {
\tprintln(\"hi\")
}
EOF
",
        );

        let path = root.join("example.go");
        fs::write(
            &path,
            "package main\n\nfunc main() {\n    println(\"hi\")\n}\n",
        )
        .expect("failed to write file");
        let session = EditorSession::open_initial_file(&path).expect("failed to open session");
        let mut state = EditorState::new(session);

        with_path_prefix(&bin_dir, || run_command(&mut state, "w"));

        // gofmt's canonical output is tab-indented; converting it would fail `gofmt -l`.
        let gofmt_output = "package main\n\nfunc main() {\n\tprintln(\"hi\")\n}\n";
        assert_eq!(state.session.active_buffer().to_string(), gofmt_output);
        assert_eq!(
            fs::read_to_string(&path).expect("failed to read saved file"),
            gofmt_output
        );
        assert!(state.save_confirmation.is_some());
    });
}

#[test]
fn command_write_keeps_whitespace_where_formats_depend_on_it() {
    for (name, text) in [
        ("Makefile", "all:\n\tcc main.c  \n"),
        ("rules.mk", "all:\n\tcc main.c\n"),
        ("notes.md", "first line  \nsecond line\n"),
        ("table.tsv", "a\tb\t\n\tc\t\n"),
        ("fix.patch", "@@ -1,2 +1,2 @@\n \n-\told\n+\tnew\n"),
    ] {
        let directory = temp_file_path("write_keeps").with_extension("");
        fs::create_dir_all(&directory).unwrap();
        let path = directory.join(name);
        let mut state = state_with_text(path.clone(), text);

        run_command(&mut state, "w");

        let expected = match name {
            // Makefiles keep tabs but are still trimmed.
            "Makefile" => "all:\n\tcc main.c\n",
            _ => text,
        };
        assert_eq!(
            state.session.active_buffer().to_string(),
            expected,
            "{name}"
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), expected, "{name}");
        let _ = fs::remove_dir_all(directory);
    }
}

#[test]
fn command_write_save_passes_can_be_disabled() {
    let text = "\tindented  \n";
    let (mut state, path) = scratch_state(text);
    state.save = crate::config::SaveConfig {
        trim_trailing_whitespace: false,
        expand_tabs: false,
    };

    run_command(&mut state, "w");

    assert_eq!(state.session.active_buffer().to_string(), text);
    assert_eq!(fs::read_to_string(&path).unwrap(), text);
}

#[test]
fn command_write_save_passes_keep_marks_on_their_lines() {
    let (mut state, _path) = scratch_state("one  \n\ttwo\nthree\t\nfour\n");
    let buffer = state.session.active_buffer_mut();
    buffer.set_mark('a', Pos::new(1, 2));
    buffer.set_mark('b', Pos::new(3, 1));

    run_command(&mut state, "w");

    let buffer = state.session.active_buffer();
    assert_eq!(buffer.to_string(), "one\n    two\nthree\nfour\n");
    assert_eq!(buffer.mark('a'), Some(Pos::new(1, 5)));
    assert_eq!(buffer.mark('b'), Some(Pos::new(3, 1)));
}

#[test]
fn command_write_formats_rust_with_cargo_fmt_and_converts_tabs_to_soft_tabs() {
    with_isolated_launch_env("write_formats_rust", |root| {
        let bin_dir = root.join("bin");
        fs::create_dir_all(&bin_dir).expect("failed to create bin dir");
        write_executable(&bin_dir.join("rustfmt"), "#!/bin/sh\nexit 0\n");
        let cargo_path = bin_dir.join("cargo");
        write_executable(
            &cargo_path,
            "#!/bin/sh
if [ \"$1\" = \"fmt\" ]; then
  file=\"$3\"
  cat <<'EOF' > \"$file\"
fn main() {
\tprintln!(\"hi\");
}
EOF
  exit 0
fi
exit 1
",
        );

        let cargo_toml = root.join("Cargo.toml");
        fs::write(
            &cargo_toml,
            "[package]\nname = \"fmt-test\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )
        .expect("failed to write Cargo.toml");
        let src_dir = root.join("src");
        fs::create_dir_all(&src_dir).expect("failed to create src dir");
        let path = src_dir.join("main.rs");
        fs::write(&path, "fn main() {\n    println!(\"hi\");\n}\n").expect("failed to write file");
        let session = EditorSession::open_initial_file(&path).expect("failed to open session");
        let mut state = EditorState::new(session);

        with_path_prefix(&bin_dir, || run_command(&mut state, "w"));

        assert_eq!(
            state.session.active_buffer().to_string(),
            "fn main() {\n    println!(\"hi\");\n}\n"
        );
        assert_eq!(
            fs::read_to_string(&path).expect("failed to read saved file"),
            "fn main() {\n    println!(\"hi\");\n}\n"
        );
        assert!(state.save_confirmation.is_some());
    });
}

#[test]
fn external_reload_drops_stale_syntax_cache() {
    let path = temp_file_path("external_reload_syntax").with_extension("rs");
    let old_text = "fn main() {\n    let value = 1;\n}\n";
    let mut state = state_with_text(path.clone(), old_text);
    let buffer_id = state.session.active_id();
    let buffer = state.session.active_buffer().clone();
    let view = state.views.entry(buffer_id).or_default();
    view.syntax_highlighter
        .replace_cache(SyntaxHighlighter::compute_cache(
            &buffer,
            SyntaxLanguage::Rust,
        ));
    assert!(view.syntax_highlighter.has_cache_for(SyntaxLanguage::Rust));

    fs::write(
        &path,
        "// inserted elsewhere\nuse std::collections::HashMap;\nfn main() {}\n",
    )
    .expect("failed to update file externally");

    state.poll_external_file_changes(Instant::now() + Duration::from_secs(1));

    let view = state.views.get(&buffer_id).expect("active view");
    assert!(
        !view
            .syntax_highlighter
            .has_any_cache_for(SyntaxLanguage::Rust)
    );
    assert_eq!(
        state.session.active_buffer().to_string(),
        "// inserted elsewhere\nuse std::collections::HashMap;\nfn main() {}\n"
    );

    let _ = fs::remove_file(path);
}

#[test]
fn command_write_clamps_cursor_after_trimming_trailing_whitespace() {
    let (mut state, _path) = scratch_state("alpha   \n");
    let active_id = state.session.active_id();
    state
        .views
        .get_mut(&active_id)
        .expect("missing active view")
        .cursor
        .cursor = Pos::new(0, 7);

    run_command(&mut state, "w");

    assert_eq!(state.active_cursor_pos(), Pos::new(0, 4));
}

#[test]
fn command_e_uses_trimmed_remainder_as_path() {
    let path_a = temp_file_path("e_trimmed_a");
    let path_b = temp_file_path("e_trimmed_b");
    let mut state = state_with_text(path_a.clone(), "alpha");
    fs::write(&path_b, "bravo").expect("failed to write test file");

    run_command(&mut state, &format!("e    {}", path_b.display()));

    assert_eq!(state.session.active_buffer().to_string(), "bravo");

    let _ = fs::remove_file(path_a);
    let _ = fs::remove_file(path_b);
}

#[test]
fn command_e_requests_syntax_analysis_for_opened_rust_file() {
    let path_a = temp_file_path("e_analysis_a");
    let path_b = temp_file_path("e_analysis_b").with_extension("rs");
    let mut state = state_with_text(path_a.clone(), "alpha");
    fs::write(&path_b, "fn main() {\n    println!(\"hi\");\n}\n")
        .expect("failed to write test file");

    run_command(&mut state, &format!("e {}", path_b.display()));
    let rust_id = state.session.active_id();
    wait_for_rust_syntax_cache(&mut state, rust_id);

    let _ = fs::remove_file(path_a);
    let _ = fs::remove_file(path_b);
}

#[test]
fn unknown_command_sets_status_message() {
    let (mut state, _path) = scratch_state("alpha");

    run_command(&mut state, "zzzz");

    assert_eq!(state.status_msg.as_deref(), Some("unknown command: zzzz"));
}

#[test]
fn explorer_command_opens_ui_buffer() {
    let (mut state, _path) = scratch_state("alpha");

    run_command(&mut state, "explorer");

    assert!(state.explorer_popup().is_some());
    assert!(
        state
            .session
            .active_meta()
            .display_name
            .contains("[explorer]")
    );
    assert!(
        state
            .session
            .active_buffer()
            .to_string()
            .lines()
            .any(|line| line == "../")
    );
    let popup = state
        .explorer_popup()
        .expect("explorer popup should be active");
    assert!(popup.title.starts_with('~'));
    assert!(popup.title.ends_with('/'));
}

#[test]
fn explorer_write_applies_rename_and_create() {
    let dir = std::env::temp_dir().join(format!(
        "redox_explorer_test_{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock went backwards")
            .as_nanos()
    ));
    fs::create_dir(&dir).expect("failed to create temp dir");
    let file_a = dir.join("a.txt");
    let file_open = dir.join("open.txt");
    fs::write(&file_a, "a").expect("failed to write fixture");
    fs::write(&file_open, "open").expect("failed to write fixture");

    let session = EditorSession::open_initial_file(&file_open).expect("failed to open session");
    let mut state = EditorState::new(session);

    run_command(&mut state, "explorer");
    {
        let buffer = state.session.active_buffer_mut();
        *buffer = TextBuffer::from_text("../\nrenamed.txt\ncreated.txt");
    }
    let _ = state.session.recompute_active_dirty();

    run_command(&mut state, "w");

    assert_eq!(
        state.status_msg.as_deref(),
        Some("renamed files: a.txt -> renamed.txt, open.txt -> created.txt")
    );
    assert!(dir.join("renamed.txt").exists());
    assert!(dir.join("created.txt").exists());
    assert!(!dir.join("a.txt").exists());

    let _ = fs::remove_file(dir.join("renamed.txt"));
    let _ = fs::remove_file(dir.join("created.txt"));
    let _ = fs::remove_file(file_open);
    let _ = fs::remove_dir(dir);
}

#[test]
fn explorer_write_creates_nested_paths() {
    let dir = std::env::temp_dir().join(format!(
        "redox_explorer_nested_test_{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock went backwards")
            .as_nanos()
    ));
    fs::create_dir(&dir).expect("failed to create temp dir");
    let file_open = dir.join("open.txt");
    fs::write(&file_open, "open").expect("failed to write fixture");

    let session = EditorSession::open_initial_file(&file_open).expect("failed to open session");
    let mut state = EditorState::new(session);

    run_command(&mut state, "explorer");
    {
        let buffer = state.session.active_buffer_mut();
        *buffer = TextBuffer::from_text("../\nfolder/nested.txt\ndeep/tree/");
    }
    let _ = state.session.recompute_active_dirty();

    run_command(&mut state, "w");

    assert_eq!(
        state.status_msg.as_deref(),
        Some("created directory: deep/tree/; renamed file: open.txt -> folder/nested.txt")
    );
    assert!(dir.join("folder").is_dir());
    assert!(dir.join("folder/nested.txt").exists());
    assert!(dir.join("deep/tree").is_dir());

    let _ = fs::remove_dir_all(dir);
}

#[test]
fn explorer_preserves_unsaved_directory_draft_across_navigation() {
    let dir = std::env::temp_dir().join(format!(
        "redox_explorer_preserve_draft_test_{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock went backwards")
            .as_nanos()
    ));
    fs::create_dir(&dir).expect("failed to create temp dir");
    let child_dir = dir.join("child");
    fs::create_dir(&child_dir).expect("failed to create child dir");
    let file_open = dir.join("open.txt");
    fs::write(&file_open, "open").expect("failed to write fixture");
    fs::write(child_dir.join("keep.txt"), "keep").expect("failed to write child fixture");

    let session = EditorSession::open_initial_file(&file_open).expect("failed to open session");
    let mut state = EditorState::new(session);
    run_command(&mut state, "explorer");

    {
        let buffer = state.session.active_buffer_mut();
        *buffer = TextBuffer::from_text("../\nchild/\nopen.txt\nroot_new.txt");
    }
    let _ = state.session.recompute_active_dirty();

    let explorer_id = state.session.active_id();
    let child_line = state
        .session
        .active_buffer()
        .to_string()
        .lines()
        .position(|line| line == "child/")
        .expect("child directory missing from explorer");
    state
        .views
        .get_mut(&explorer_id)
        .expect("missing explorer view")
        .cursor
        .cursor = Pos::new(child_line, 0);
    state.apply_input(InputAction::SurfaceOpenSelected, 80, 24);
    assert!(!state.session.any_dirty());
    for command in ["qa", "wqa"] {
        run_command(&mut state, command);
        assert!(!state.should_quit);
        assert!(
            state
                .status_msg
                .as_deref()
                .unwrap()
                .contains("unsaved changes")
        );
        assert_eq!(state.session.active_id(), explorer_id);
        assert!(!dir.join("root_new.txt").exists());
    }
    state.surface_go_parent();

    assert!(
        state
            .session
            .active_buffer()
            .to_string()
            .contains("root_new.txt")
    );

    let _ = fs::remove_dir_all(dir);
}

#[test]
fn explorer_write_applies_cached_drafts_from_multiple_directories() {
    let dir = std::env::temp_dir().join(format!(
        "redox_explorer_multi_dir_write_test_{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock went backwards")
            .as_nanos()
    ));
    fs::create_dir(&dir).expect("failed to create temp dir");
    let child_dir = dir.join("child");
    fs::create_dir(&child_dir).expect("failed to create child dir");
    let file_open = dir.join("open.txt");
    fs::write(&file_open, "open").expect("failed to write fixture");
    fs::write(child_dir.join("keep.txt"), "keep").expect("failed to write child fixture");

    let session = EditorSession::open_initial_file(&file_open).expect("failed to open session");
    let mut state = EditorState::new(session);
    run_command(&mut state, "explorer");

    {
        let buffer = state.session.active_buffer_mut();
        *buffer = TextBuffer::from_text("../\nchild/\nopen.txt\nroot_new.txt");
    }
    let _ = state.session.recompute_active_dirty();

    let explorer_id = state.session.active_id();
    let child_line = state
        .session
        .active_buffer()
        .to_string()
        .lines()
        .position(|line| line == "child/")
        .expect("child directory missing from explorer");
    state
        .views
        .get_mut(&explorer_id)
        .expect("missing explorer view")
        .cursor
        .cursor = Pos::new(child_line, 0);
    state.apply_input(InputAction::SurfaceOpenSelected, 80, 24);

    {
        let buffer = state.session.active_buffer_mut();
        *buffer = TextBuffer::from_text("../\nkeep.txt\nchild_new.txt");
    }
    let _ = state.session.recompute_active_dirty();

    run_command(&mut state, "w");

    assert!(dir.join("root_new.txt").exists());
    assert!(child_dir.join("child_new.txt").exists());
    assert_eq!(
        state.status_msg.as_deref(),
        Some("created files: root_new.txt, child_new.txt")
    );

    let _ = fs::remove_dir_all(dir);
}

#[test]
fn explorer_write_insert_in_middle_preserves_existing_file_contents() {
    let dir = std::env::temp_dir().join(format!(
        "redox_explorer_insert_middle_test_{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock went backwards")
            .as_nanos()
    ));
    fs::create_dir(&dir).expect("failed to create temp dir");
    let file_a = dir.join("a.txt");
    let file_b = dir.join("b.txt");
    fs::write(&file_a, "alpha").expect("failed to write fixture");
    fs::write(&file_b, "beta").expect("failed to write fixture");

    let session = EditorSession::open_initial_file(&file_a).expect("failed to open session");
    let mut state = EditorState::new(session);
    run_command(&mut state, "explorer");
    {
        let buffer = state.session.active_buffer_mut();
        *buffer = TextBuffer::from_text("../\na.txt\nnew.txt\nb.txt");
    }
    let _ = state.session.recompute_active_dirty();

    run_command(&mut state, "w");

    assert_eq!(
        fs::read_to_string(&file_a).expect("failed to read a.txt"),
        "alpha"
    );
    assert_eq!(
        fs::read_to_string(&file_b).expect("failed to read b.txt"),
        "beta"
    );
    assert_eq!(
        fs::read_to_string(dir.join("new.txt")).expect("failed to read new.txt"),
        ""
    );

    let _ = fs::remove_file(file_a);
    let _ = fs::remove_file(file_b);
    let _ = fs::remove_file(dir.join("new.txt"));
    let _ = fs::remove_dir(dir);
}

#[test]
fn explorer_write_requires_confirmation_for_deletes() {
    let dir = std::env::temp_dir().join(format!(
        "redox_explorer_confirm_delete_test_{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock went backwards")
            .as_nanos()
    ));
    fs::create_dir(&dir).expect("failed to create temp dir");
    let file_keep = dir.join("a_keep.txt");
    let file_delete = dir.join("z_delete.txt");
    fs::write(&file_keep, "keep").expect("failed to write fixture");
    fs::write(&file_delete, "delete").expect("failed to write fixture");

    let session = EditorSession::open_initial_file(&file_keep).expect("failed to open session");
    let mut state = EditorState::new(session);
    run_command(&mut state, "explorer");
    {
        let buffer = state.session.active_buffer_mut();
        *buffer = TextBuffer::from_text("../\na_keep.txt");
    }
    let _ = state.session.recompute_active_dirty();

    run_command(&mut state, "w");
    assert!(file_delete.exists());
    let msg = state
        .status_msg
        .as_deref()
        .expect("missing confirmation prompt");
    assert!(msg.contains("confirm deletion of 1 entry"));
    assert!(msg.contains("z_delete.txt"));
    assert_eq!(
        state.status_msg_line_styles,
        vec![
            StatusMessageStyle::Normal,
            StatusMessageStyle::Normal,
            StatusMessageStyle::Dim
        ]
    );
    assert!(state.status_message_is_sticky());

    state.apply_input(
        InputAction::Motion {
            motion: Motion::Down,
            count: 1,
        },
        80,
        24,
    );
    assert!(
        state
            .status_msg
            .as_deref()
            .is_some_and(|msg| msg.contains("confirm deletion of 1 entry"))
    );

    state.apply_input(InputAction::ConfirmExplorerDelete, 80, 24);
    assert!(!file_delete.exists());
    assert_eq!(
        state.status_msg.as_deref(),
        Some("deleted file: z_delete.txt")
    );

    let _ = fs::remove_file(file_keep);
    let _ = fs::remove_dir(dir);
}

#[test]
fn explorer_write_delete_file_and_create_directory_still_requires_delete_confirmation() {
    let dir = std::env::temp_dir().join(format!(
        "redox_explorer_delete_create_kind_test_{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock went backwards")
            .as_nanos()
    ));
    fs::create_dir(&dir).expect("failed to create temp dir");
    let file_keep = dir.join("keep.txt");
    let file_delete = dir.join("delete.txt");
    fs::write(&file_keep, "keep").expect("failed to write fixture");
    fs::write(&file_delete, "delete").expect("failed to write fixture");

    let session = EditorSession::open_initial_file(&file_keep).expect("failed to open session");
    let mut state = EditorState::new(session);
    run_command(&mut state, "explorer");
    {
        let buffer = state.session.active_buffer_mut();
        *buffer = TextBuffer::from_text("../\nkeep.txt\nfresh/");
    }
    let _ = state.session.recompute_active_dirty();

    run_command(&mut state, "w");

    assert!(file_delete.exists());
    assert!(!dir.join("fresh").exists());
    let msg = state
        .status_msg
        .as_deref()
        .expect("missing confirmation prompt");
    assert!(msg.contains("confirm deletion of 1 entry"));
    assert!(msg.contains("delete.txt"));

    state.apply_input(InputAction::ConfirmExplorerDelete, 80, 24);

    assert_eq!(
        state.status_msg.as_deref(),
        Some("created directory: fresh/; deleted file: delete.txt")
    );
    assert!(!file_delete.exists());
    assert!(dir.join("fresh").is_dir());

    let _ = fs::remove_file(file_keep);
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn explorer_write_recursively_deletes_non_empty_directory_after_confirmation() {
    let dir = std::env::temp_dir().join(format!(
        "redox_explorer_confirm_delete_dir_test_{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock went backwards")
            .as_nanos()
    ));
    fs::create_dir(&dir).expect("failed to create temp dir");
    let file_keep = dir.join("a_keep.txt");
    let doomed_dir = dir.join("nested");
    fs::write(&file_keep, "keep").expect("failed to write fixture");
    fs::create_dir(&doomed_dir).expect("failed to create nested fixture");
    fs::write(doomed_dir.join("child.txt"), "child").expect("failed to write child fixture");

    let session = EditorSession::open_initial_file(&file_keep).expect("failed to open session");
    let mut state = EditorState::new(session);
    run_command(&mut state, "explorer");
    {
        let buffer = state.session.active_buffer_mut();
        *buffer = TextBuffer::from_text("../\na_keep.txt");
    }
    let _ = state.session.recompute_active_dirty();

    run_command(&mut state, "w");
    assert!(doomed_dir.exists());
    let msg = state
        .status_msg
        .as_deref()
        .expect("missing confirmation prompt");
    assert!(msg.contains("confirm deletion of 2 entries"));
    assert!(msg.contains("nested/"));
    assert!(msg.contains("nested/child.txt"));
    assert!(msg.contains("\n nested/"));
    assert!(msg.contains("\npress y"));

    state.apply_input(InputAction::ConfirmExplorerDelete, 80, 24);
    assert!(!doomed_dir.exists());
    assert_eq!(
        state.status_msg.as_deref(),
        Some("deleted directory: nested/")
    );

    let _ = fs::remove_file(file_keep);
    let _ = fs::remove_dir(dir);
}

#[test]
fn explorer_write_multi_directory_delete_confirmation_includes_directory_context() {
    let dir = std::env::temp_dir().join(format!(
        "redox_explorer_multi_dir_confirm_delete_test_{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock went backwards")
            .as_nanos()
    ));
    fs::create_dir(&dir).expect("failed to create temp dir");
    let child_dir = dir.join("child");
    fs::create_dir(&child_dir).expect("failed to create child dir");
    let file_open = dir.join("open.txt");
    let root_delete = dir.join("duplicate.txt");
    let child_delete = child_dir.join("duplicate.txt");
    fs::write(&file_open, "open").expect("failed to write open fixture");
    fs::write(&root_delete, "root").expect("failed to write root fixture");
    fs::write(&child_delete, "child").expect("failed to write child fixture");

    let session = EditorSession::open_initial_file(&file_open).expect("failed to open session");
    let mut state = EditorState::new(session);
    run_command(&mut state, "explorer");

    {
        let buffer = state.session.active_buffer_mut();
        *buffer = TextBuffer::from_text("../\nchild/\nopen.txt");
    }
    let _ = state.session.recompute_active_dirty();

    let explorer_id = state.session.active_id();
    let child_line = state
        .session
        .active_buffer()
        .to_string()
        .lines()
        .position(|line| line == "child/")
        .expect("child directory missing from explorer");
    state
        .views
        .get_mut(&explorer_id)
        .expect("missing explorer view")
        .cursor
        .cursor = Pos::new(child_line, 0);
    state.apply_input(InputAction::SurfaceOpenSelected, 80, 24);

    {
        let buffer = state.session.active_buffer_mut();
        *buffer = TextBuffer::from_text("../");
    }
    let _ = state.session.recompute_active_dirty();

    state.surface_go_parent();
    run_command(&mut state, "w");

    let msg = state
        .status_msg
        .as_deref()
        .expect("missing confirmation prompt");
    assert!(msg.contains("confirm deletion of 2 entries"));
    assert!(msg.contains("./duplicate.txt"));
    assert!(msg.contains("child/duplicate.txt"));

    let _ = fs::remove_file(file_open);
    let _ = fs::remove_file(root_delete);
    let _ = fs::remove_file(child_delete);
    let _ = fs::remove_dir(child_dir);
    let _ = fs::remove_dir(dir);
}

#[test]
fn explorer_write_preserves_cursor_line_when_still_in_range() {
    let dir = std::env::temp_dir().join(format!(
        "redox_explorer_cursor_preserve_test_{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock went backwards")
            .as_nanos()
    ));
    fs::create_dir(&dir).expect("failed to create temp dir");
    fs::write(dir.join("a.txt"), "a").expect("failed to write fixture");
    fs::write(dir.join("b.txt"), "b").expect("failed to write fixture");
    let file_open = dir.join("open.txt");
    fs::write(&file_open, "open").expect("failed to write fixture");

    let session = EditorSession::open_initial_file(&file_open).expect("failed to open session");
    let mut state = EditorState::new(session);
    run_command(&mut state, "explorer");

    let id = state.session.active_id();
    state
        .views
        .get_mut(&id)
        .expect("missing explorer view")
        .cursor
        .cursor
        .line = 2;

    {
        let buffer = state.session.active_buffer_mut();
        *buffer = TextBuffer::from_text("../\na.txt\nrenamed.txt\nopen.txt");
    }
    let _ = state.session.recompute_active_dirty();

    run_command(&mut state, "w");

    let cursor_line = state
        .views
        .get(&id)
        .expect("missing explorer view")
        .cursor
        .cursor
        .line;
    assert_eq!(cursor_line, 2);

    let _ = fs::remove_file(dir.join("a.txt"));
    let _ = fs::remove_file(dir.join("renamed.txt"));
    let _ = fs::remove_file(file_open);
    let _ = fs::remove_dir(dir);
}

#[test]
fn explorer_write_clamps_cursor_to_bottom_when_lines_are_removed() {
    let dir = std::env::temp_dir().join(format!(
        "redox_explorer_cursor_clamp_test_{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock went backwards")
            .as_nanos()
    ));
    fs::create_dir(&dir).expect("failed to create temp dir");
    fs::write(dir.join("a.txt"), "a").expect("failed to write fixture");
    fs::write(dir.join("b.txt"), "b").expect("failed to write fixture");
    fs::write(dir.join("c.txt"), "c").expect("failed to write fixture");
    let file_open = dir.join("open.txt");
    fs::write(&file_open, "open").expect("failed to write fixture");

    let session = EditorSession::open_initial_file(&file_open).expect("failed to open session");
    let mut state = EditorState::new(session);
    run_command(&mut state, "explorer");

    let id = state.session.active_id();
    state
        .views
        .get_mut(&id)
        .expect("missing explorer view")
        .cursor
        .cursor
        .line = 4;

    {
        let buffer = state.session.active_buffer_mut();
        *buffer = TextBuffer::from_text("../\na.txt");
    }
    let _ = state.session.recompute_active_dirty();

    run_command(&mut state, "w");
    state.apply_input(InputAction::ConfirmExplorerDelete, 80, 24);

    let cursor_line = state
        .views
        .get(&id)
        .expect("missing explorer view")
        .cursor
        .cursor
        .line;
    assert_eq!(cursor_line, 1);

    let _ = fs::remove_file(dir.join("a.txt"));
    let _ = fs::remove_file(file_open);
    let _ = fs::remove_dir(dir);
}

#[test]
fn explorer_rename_updates_hidden_buffer_path_for_bprev() {
    let dir = std::env::temp_dir().join(format!(
        "redox_explorer_hidden_rename_test_{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock went backwards")
            .as_nanos()
    ));
    fs::create_dir(&dir).expect("failed to create temp dir");
    let current = dir.join("current.txt");
    let victim = dir.join("victim.txt");
    let renamed = dir.join("renamed.txt");
    fs::write(&current, "current").expect("failed to write current fixture");
    fs::write(&victim, "victim").expect("failed to write victim fixture");

    let session = EditorSession::open_initial_file(&current).expect("failed to open session");
    let mut state = EditorState::new(session);
    let current_id = state.session.active_id();

    run_command(&mut state, &format!("e {}", victim.display()));
    let victim_id = state.session.active_id();
    run_command(&mut state, "bp");
    assert_eq!(state.session.active_id(), current_id);

    run_command(&mut state, "explorer");
    {
        let buffer = state.session.active_buffer_mut();
        *buffer = TextBuffer::from_text("../\ncurrent.txt\nrenamed.txt");
    }
    let _ = state.session.recompute_active_dirty();

    run_command(&mut state, "w");
    run_command(&mut state, "q");

    run_command(&mut state, "bp");
    assert_eq!(state.session.active_id(), victim_id);
    let renamed = std::fs::canonicalize(&renamed).expect("renamed file should exist");
    assert_eq!(state.session.active_meta().path.as_ref(), Some(&renamed));
    assert_eq!(state.session.summaries().len(), 2);

    run_command(&mut state, &format!("e {}", renamed.display()));
    assert_eq!(state.session.active_id(), victim_id);
    assert_eq!(state.session.summaries().len(), 2);

    let _ = fs::remove_file(current);
    let _ = fs::remove_file(renamed);
    let _ = fs::remove_dir(dir);
}

#[cfg(unix)]
#[test]
fn explorer_deletion_failure_after_commit_still_syncs_renames() {
    use std::os::unix::fs::PermissionsExt;
    let dir = temp_file_path("explorer_unfinished_delete").with_extension("");
    let locked = dir.join("stuck/locked");
    fs::create_dir_all(&locked).expect("failed to create temp dir");
    fs::write(locked.join("file.txt"), "kept").unwrap();
    let current = dir.join("current.txt");
    let victim = dir.join("victim.txt");
    fs::write(&current, "current").unwrap();
    fs::write(&victim, "victim").unwrap();
    // A read-only directory makes remove_dir_all fail after the rename succeeded.
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o555)).unwrap();
    if fs::write(locked.join("probe"), "").is_ok() {
        // Running as root ignores permissions; nothing to test.
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
        let _ = fs::remove_dir_all(dir);
        return;
    }

    let session = EditorSession::open_initial_file(&current).expect("failed to open session");
    let mut state = EditorState::new(session);
    run_command(&mut state, &format!("e {}", victim.display()));
    let victim_id = state.session.active_id();
    run_command(&mut state, "bp");

    run_command(&mut state, "explorer");
    *state.session.active_buffer_mut() = TextBuffer::from_text("../\ncurrent.txt\nrenamed.txt");
    let _ = state.session.recompute_active_dirty();
    run_command(&mut state, "w");
    state.apply_input(InputAction::ConfirmExplorerDelete, 80, 24);

    let status = state.status_msg.clone().unwrap_or_default();
    assert!(
        status.contains("renamed file: victim.txt -> renamed.txt"),
        "{status}"
    );
    assert!(status.contains("could not finish deleting"), "{status}");
    // What could not be deleted is back under its own name, not a hidden one.
    assert_eq!(fs::read_to_string(locked.join("file.txt")).unwrap(), "kept");
    let renamed = fs::canonicalize(dir.join("renamed.txt")).unwrap();
    assert_eq!(
        state.session.meta(victim_id).unwrap().path.as_ref(),
        Some(&renamed)
    );

    fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn explorer_delete_removes_hidden_buffer_from_mru() {
    let dir = std::env::temp_dir().join(format!(
        "redox_explorer_hidden_delete_test_{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock went backwards")
            .as_nanos()
    ));
    fs::create_dir(&dir).expect("failed to create temp dir");
    let current = dir.join("current.txt");
    let doomed = dir.join("doomed.txt");
    fs::write(&current, "current").expect("failed to write current fixture");
    fs::write(&doomed, "doomed").expect("failed to write doomed fixture");

    let session = EditorSession::open_initial_file(&current).expect("failed to open session");
    let mut state = EditorState::new(session);
    let current_id = state.session.active_id();

    run_command(&mut state, &format!("e {}", doomed.display()));
    let doomed_id = state.session.active_id();
    run_command(&mut state, "bp");
    assert_eq!(state.session.active_id(), current_id);

    run_command(&mut state, "explorer");
    {
        let buffer = state.session.active_buffer_mut();
        *buffer = TextBuffer::from_text("../\ncurrent.txt");
    }
    let _ = state.session.recompute_active_dirty();

    run_command(&mut state, "w");
    state.apply_input(InputAction::ConfirmExplorerDelete, 80, 24);
    run_command(&mut state, "q");

    assert_eq!(state.session.summaries().len(), 1);
    assert!(state.session.meta(doomed_id).is_none());

    run_command(&mut state, "bp");
    assert_eq!(state.session.active_id(), current_id);
    assert_eq!(state.status_msg.as_deref(), Some("only one buffer"));

    let _ = fs::remove_file(current);
    let _ = fs::remove_dir(dir);
}

#[test]
fn explorer_delete_of_return_target_creates_placeholder_buffer() {
    let dir = std::env::temp_dir().join(format!(
        "redox_explorer_delete_return_target_test_{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock went backwards")
            .as_nanos()
    ));
    fs::create_dir(&dir).expect("failed to create temp dir");
    let doomed = dir.join("doomed.txt");
    fs::write(&doomed, "doomed").expect("failed to write doomed fixture");

    let session = EditorSession::open_initial_file(&doomed).expect("failed to open session");
    let mut state = EditorState::new(session);

    run_command(&mut state, "explorer");
    {
        let buffer = state.session.active_buffer_mut();
        *buffer = TextBuffer::from_text("../");
    }
    let _ = state.session.recompute_active_dirty();

    run_command(&mut state, "w");
    state.apply_input(InputAction::ConfirmExplorerDelete, 80, 24);

    assert!(state.explorer_popup().is_some());
    assert!(state.explorer_background_is_placeholder_blank());

    run_command(&mut state, "q");
    assert!(state.should_quit);

    let _ = fs::remove_dir(dir);
}

#[test]
fn explorer_q_closes_surface_buffer_only() {
    let (mut state, _path) = scratch_state("alpha");
    let return_to = state.session.active_id();

    run_command(&mut state, "explorer");
    assert!(state.explorer_popup().is_some());

    run_command(&mut state, "q");

    assert!(!state.should_quit);
    assert!(state.explorer_popup().is_none());
    assert_eq!(state.session.active_id(), return_to);
}

#[test]
fn explorer_q_from_directory_launch_quits_in_one_step() {
    with_global_test_state_lock(|| {
        let dir = std::env::temp_dir().join(format!(
            "redox_explorer_single_q_test_{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("clock went backwards")
                .as_nanos()
        ));
        fs::create_dir(&dir).expect("failed to create temp dir");
        fs::write(dir.join("a.txt"), "alpha").expect("failed to write fixture");

        let session =
            EditorSession::open_initial_unnamed().expect("failed to open unnamed session");
        let mut state = EditorState::new(session);
        state
            .open_explorer_at_path(dir.clone())
            .expect("failed to open explorer");
        assert!(state.explorer_popup().is_some());

        run_command(&mut state, "q");

        assert!(state.should_quit);

        let _ = fs::remove_dir_all(dir);
    });
}

#[test]
fn explorer_file_open_replaces_empty_startup_background_buffer() {
    with_global_test_state_lock(|| {
        let dir = std::env::temp_dir().join(format!(
            "redox_explorer_file_replaces_startup_test_{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("clock went backwards")
                .as_nanos()
        ));
        fs::create_dir(&dir).expect("failed to create temp dir");
        let file_path = dir.join("a.txt");
        fs::write(&file_path, "alpha").expect("failed to write fixture");

        let session =
            EditorSession::open_initial_unnamed().expect("failed to open unnamed session");
        let placeholder_id = session.active_id();
        let mut state = EditorState::new(session);
        state
            .open_explorer_at_path(dir.clone())
            .expect("failed to open explorer");
        assert!(state.explorer_background_is_placeholder_blank());

        let explorer_id = state.session.active_id();
        let file_line = state
            .session
            .active_buffer()
            .to_string()
            .lines()
            .position(|line| line == "a.txt")
            .expect("file missing from explorer");
        state
            .views
            .get_mut(&explorer_id)
            .expect("missing explorer view")
            .cursor
            .cursor = Pos::new(file_line, 0);

        state.apply_input(InputAction::SurfaceOpenSelected, 80, 24);

        assert!(state.session.buffer(placeholder_id).is_none());
        assert!(state.session.buffer(explorer_id).is_none());
        assert_eq!(state.session.summaries().len(), 1);
        let expected_path = fs::canonicalize(&file_path).unwrap_or(file_path.clone());
        assert_eq!(
            state.session.active_meta().path.as_ref(),
            Some(&expected_path)
        );

        run_command(&mut state, "bp");
        assert_eq!(state.status_msg.as_deref(), Some("only one buffer"));

        let _ = fs::remove_dir_all(dir);
    });
}

#[test]
fn explorer_enter_opens_file_and_closes_explorer() {
    let dir = std::env::temp_dir().join(format!(
        "redox_explorer_enter_test_{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock went backwards")
            .as_nanos()
    ));
    fs::create_dir(&dir).expect("failed to create temp dir");
    let file_a = dir.join("a.rs");
    let file_open = dir.join("open.txt");
    fs::write(&file_a, "fn main() {}\n").expect("failed to write fixture");
    fs::write(&file_open, "open").expect("failed to write fixture");

    let session = EditorSession::open_initial_file(&file_open).expect("failed to open session");
    let mut state = EditorState::new(session);
    run_command(&mut state, "explorer");

    {
        let text = state.session.active_buffer().to_string();
        let target_line = text
            .lines()
            .position(|line| line == "a.rs")
            .expect("a.rs missing from explorer listing");
        let id = state.session.active_id();
        state
            .views
            .get_mut(&id)
            .expect("missing explorer view")
            .cursor
            .cursor
            .line = target_line;
    }

    state.apply_input(InputAction::SurfaceOpenSelected, 80, 24);

    assert!(state.explorer_popup().is_none());
    assert_eq!(state.session.active_buffer().to_string(), "fn main() {}\n");
    let rust_id = state.session.active_id();
    wait_for_rust_syntax_cache(&mut state, rust_id);

    let _ = fs::remove_file(file_a);
    let _ = fs::remove_file(file_open);
    let _ = fs::remove_dir(dir);
}

#[test]
fn explorer_opens_with_cursor_on_current_file() {
    let dir = std::env::temp_dir().join(format!(
        "redox_explorer_cursor_test_{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock went backwards")
            .as_nanos()
    ));
    fs::create_dir(&dir).expect("failed to create temp dir");
    let file_a = dir.join("a.txt");
    let file_open = dir.join("open.txt");
    fs::write(&file_a, "aaa").expect("failed to write fixture");
    fs::write(&file_open, "open").expect("failed to write fixture");

    let session = EditorSession::open_initial_file(&file_open).expect("failed to open session");
    let mut state = EditorState::new(session);
    run_command(&mut state, "explorer");

    let line_idx = state
        .session
        .active_buffer()
        .to_string()
        .lines()
        .position(|line| line == "open.txt")
        .expect("open.txt missing from explorer");
    let active = state.session.active_id();
    let cursor_line = state
        .views
        .get(&active)
        .expect("missing explorer view")
        .cursor
        .cursor
        .line;
    assert_eq!(cursor_line, line_idx);

    let _ = fs::remove_file(file_a);
    let _ = fs::remove_file(file_open);
    let _ = fs::remove_dir(dir);
}

#[test]
fn explorer_motion_uses_no_scrolloff_and_clamps_window_scroll() {
    let dir = std::env::temp_dir().join(format!(
        "redox_explorer_scrolloff_test_{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock went backwards")
            .as_nanos()
    ));
    fs::create_dir(&dir).expect("failed to create temp dir");
    let file_open = dir.join("open.txt");
    fs::write(&file_open, "open").expect("failed to write fixture");
    for i in 0..12 {
        fs::write(dir.join(format!("f{i}.txt")), "x").expect("failed to write fixture");
    }

    let session = EditorSession::open_initial_file(&file_open).expect("failed to open session");
    let mut state = EditorState::new(session);
    run_command(&mut state, "explorer");

    let id = state.session.active_id();
    state
        .views
        .get_mut(&id)
        .expect("missing explorer view")
        .cursor
        .cursor
        .line = 0;

    // Small viewport (text height 5) used to reproduce prior scrolloff behaviour.
    state.apply_input(
        InputAction::Motion {
            motion: Motion::Down,
            count: 1,
        },
        80,
        6,
    );
    assert_eq!(
        state
            .views
            .get(&id)
            .expect("missing explorer view")
            .cursor
            .scroll_y_lines,
        0
    );

    state.apply_input(
        InputAction::Motion {
            motion: Motion::Down,
            count: 999,
        },
        80,
        6,
    );
    let total_lines = state.session.active_buffer().len_lines().max(1);
    let text_vh = 6usize.saturating_sub(STATUS_BAR_HEIGHT_ROWS);
    let max_top = total_lines.saturating_sub(text_vh);
    assert!(
        state
            .views
            .get(&id)
            .expect("missing explorer view")
            .cursor
            .scroll_y_lines
            <= max_top
    );

    let _ = fs::remove_dir_all(dir);
}

#[test]
fn explorer_parent_entry_navigation_selects_previous_directory() {
    let root = std::env::temp_dir().join(format!(
        "redox_explorer_parent_entry_test_{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock went backwards")
            .as_nanos()
    ));
    let child = root.join("child");
    fs::create_dir_all(root.join("aaa")).expect("failed to create fixture dir");
    fs::create_dir_all(root.join("zzz")).expect("failed to create fixture dir");
    fs::create_dir_all(&child).expect("failed to create fixture dir");
    let child_file = child.join("open.txt");
    fs::write(&child_file, "open").expect("failed to write fixture");

    let session = EditorSession::open_initial_file(&child_file).expect("failed to open session");
    let mut state = EditorState::new(session);
    state
        .open_explorer_at_path(child.clone())
        .expect("failed to open explorer");

    let parent_line = state
        .session
        .active_buffer()
        .to_string()
        .lines()
        .position(|line| line == "../")
        .expect("parent entry missing from listing");
    let active = state.session.active_id();
    state
        .views
        .get_mut(&active)
        .expect("missing explorer view")
        .cursor
        .cursor
        .line = parent_line;

    state.apply_input(InputAction::SurfaceOpenSelected, 80, 24);

    let popup = state
        .explorer_popup()
        .expect("explorer popup should stay open");
    let expected_parent = fs::canonicalize(&root).expect("failed to canonicalize root");
    assert_eq!(popup.dir_path, expected_parent);

    let child_line = state
        .session
        .active_buffer()
        .to_string()
        .lines()
        .position(|line| line == "child/")
        .expect("child directory missing from parent listing");
    let cursor_line = state
        .views
        .get(&active)
        .expect("missing explorer view")
        .cursor
        .cursor
        .line;
    assert_eq!(cursor_line, child_line);

    let _ = fs::remove_dir_all(root);
}

#[test]
fn half_page_scroll_centers_cursor_and_remembers_counts() {
    use minui::{Event, KeyKind, KeyModifiers, KeyWithModifiers};

    for mode in [
        EditorMode::Normal,
        EditorMode::Visual,
        EditorMode::VisualLine,
        EditorMode::VisualBlock,
    ] {
        let (mut state, _path) = scratch_state(&"  line\n".repeat(100));
        state.scrolloff_rows = 0;
        state.mode = mode;
        let id = state.session.active_id();
        let view = state.views.get_mut(&id).unwrap();
        view.cursor.place_cursor(Pos::new(3, 4));
        view.visual_anchor = (mode != EditorMode::Normal).then_some(Pos::new(3, 4));
        let anchor = view.visual_anchor;

        // Seven text rows: default half-window distance rounds down to three.
        for (keys, line, top) in [
            ("d", 6, 3),
            ("u", 3, 0),
            ("u", 0, 0),
            ("u", 0, 0),
            ("2d", 2, 0),
            ("d", 4, 1),
            ("u", 2, 0),
            ("999d", 9, 6),
            ("u", 2, 0),
        ] {
            for character in keys.chars() {
                let event = if character.is_ascii_digit() {
                    Event::Character(character)
                } else {
                    Event::KeyWithModifiers(KeyWithModifiers {
                        key: KeyKind::Char(character),
                        mods: KeyModifiers::ctrl(),
                    })
                };
                let action =
                    crate::input::map_event_with_state(&mut state.input, state.mode, &event);
                state.apply_input(action, 80, 8);
            }
            let view = state.views.get(&id).unwrap();
            assert_eq!(view.cursor.cursor.line, line, "{mode:?}: {keys}");
            assert_eq!(view.cursor.scroll_y_lines, top, "{mode:?}: {keys}");
            if line > 0 {
                assert_eq!(view.cursor.cursor.col, 2);
            }
            assert_eq!(view.visual_anchor, anchor);
            assert_eq!(state.mode, mode);
        }
        assert_eq!(
            crate::input::map_event_with_state(&mut state.input, mode, &Event::Character('j'),),
            InputAction::Motion {
                motion: Motion::Down,
                count: 1
            }
        );
        assert!(!state.session.active_meta().dirty);
    }
}

#[test]
fn half_page_scroll_stops_at_file_boundaries_and_handles_tiny_windows() {
    for height in [1, 2, 8, 9] {
        let (mut state, _path) = scratch_state(&large_text(120));
        state.scrolloff_rows = 0;
        let id = state.session.active_id();
        let text_height = height - STATUS_BAR_HEIGHT_ROWS;
        let last_line = state.session.active_buffer().len_lines() - 1;
        let down = InputAction::ScrollHalfPage {
            down: true,
            count: None,
        };
        let up = InputAction::ScrollHalfPage {
            down: false,
            count: None,
        };
        state.apply_input(down.clone(), 80, height);
        assert_eq!(
            state.active_cursor_pos().line,
            if text_height == 0 {
                0
            } else {
                (text_height / 2).max(1)
            }
        );
        for _ in 0..130 {
            state.apply_input(down.clone(), 80, height);
        }
        let view = state.views.get(&id).unwrap();
        assert_eq!(
            view.cursor.cursor.line,
            if text_height == 0 { 0 } else { last_line }
        );
        assert_eq!(
            view.cursor.scroll_y_lines,
            if text_height == 0 {
                0
            } else {
                last_line.saturating_sub(text_height / 2)
            }
        );
        let position = view.cursor.cursor;
        let top = view.cursor.scroll_y_lines;
        state.apply_input(down, 80, height);
        assert_eq!(state.active_cursor_pos(), position);
        assert_eq!(state.views.get(&id).unwrap().cursor.scroll_y_lines, top);
        for _ in 0..130 {
            state.apply_input(up.clone(), 80, height);
        }
        assert_eq!(state.active_cursor_pos().line, 0);
        assert_eq!(state.views.get(&id).unwrap().cursor.scroll_y_lines, 0);
    }
}

#[test]
fn zz_centers_cursor_line_except_at_top_of_file() {
    let text = large_text(120);
    let (mut state, _path) = scratch_state(&text);
    let id = state.session.active_id();
    let viewport_height_rows = 8usize;
    let text_vh = viewport_height_rows.saturating_sub(STATUS_BAR_HEIGHT_ROWS);
    let center_row = text_vh / 2;

    {
        let view = state.views.get_mut(&id).expect("missing view");
        view.cursor.cursor = Pos::new(0, 0);
        view.cursor.scroll_y_lines = 10;
    }
    state.apply_input(InputAction::CenterCursorLine, 80, viewport_height_rows);
    assert_eq!(
        state
            .views
            .get(&id)
            .expect("missing view")
            .cursor
            .scroll_y_lines,
        0
    );

    let last_line = state.session.active_buffer().len_lines().saturating_sub(1);
    {
        let view = state.views.get_mut(&id).expect("missing view");
        view.cursor.cursor = Pos::new(last_line, 0);
    }
    state.apply_input(InputAction::CenterCursorLine, 80, viewport_height_rows);
    let view = state.views.get(&id).expect("missing view");
    assert_eq!(
        view.cursor.scroll_y_lines,
        last_line.saturating_sub(center_row)
    );
    assert_eq!(view.cursor.cursor.line, last_line);
}

#[test]
fn open_line_actions_enter_insert_and_insert_blank_line() {
    let cases = [
        ("below", Pos::new(0, 0), InputAction::OpenLineBelow),
        ("above", Pos::new(1, 0), InputAction::OpenLineAbove),
    ];

    for (case_name, initial_cursor, action) in cases {
        let path = temp_file_path(&format!("open_line_{case_name}"));
        let mut state = state_with_text(path.clone(), "one\ntwo");
        let buffer_id = state.session.active_id();
        state
            .views
            .get_mut(&buffer_id)
            .expect("missing view")
            .cursor
            .cursor = initial_cursor;

        state.apply_input(action, 80, 24);

        assert_eq!(state.mode, EditorMode::Insert, "{case_name}");
        assert_eq!(
            state.session.active_buffer().to_string(),
            "one\n\ntwo",
            "{case_name}"
        );
        assert_eq!(
            state
                .views
                .get(&buffer_id)
                .expect("missing view")
                .cursor
                .cursor,
            Pos::new(1, 0),
            "{case_name}"
        );

        let _ = fs::remove_file(path);
    }
}
#[test]
fn first_edit_forces_full_load_before_mutation() {
    let text = large_text(8000);
    let (mut state, _path) = scratch_state(&text);
    assert_eq!(
        state.session.active_buffer_load_status().phase,
        BufferLoadPhase::Loading
    );

    state.apply_input(InputAction::EnterInsert(InsertKind::Insert), 80, 24);
    state.apply_input(InputAction::InsertChar('X'), 80, 24);

    assert_eq!(
        state.session.active_buffer_load_status().phase,
        BufferLoadPhase::Complete
    );
    assert_eq!(
        state.session.active_buffer().to_string(),
        format!("X{text}")
    );
}

#[test]
fn write_command_forces_full_load_while_loading() {
    let text = large_text(8500);
    let (mut state, path) = scratch_state(&text);
    assert_eq!(
        state.session.active_buffer_load_status().phase,
        BufferLoadPhase::Loading
    );

    run_command(&mut state, "w");

    assert_eq!(
        state.session.active_buffer_load_status().phase,
        BufferLoadPhase::Complete
    );
    assert_eq!(
        fs::read_to_string(&path).expect("failed to read file"),
        text
    );
}

#[test]
fn pump_active_loading_extends_loaded_content() {
    let text = large_text(10_000);
    let (mut state, _path) = scratch_state(&text);
    let before_lines = state.session.active_buffer().len_lines();

    for _ in 0..8 {
        state.pump_active_loading(20);
        state.apply_input(
            InputAction::Motion {
                motion: Motion::Down,
                count: 120,
            },
            80,
            24,
        );
    }

    let after_lines = state.session.active_buffer().len_lines();
    assert!(after_lines > before_lines);
}

#[test]
fn load_failure_sets_status_and_blocks_mutation() {
    let path = temp_file_path("load_failure_status");
    let mut file = fs::File::create(&path).expect("failed to create temp file");
    let prefix = "ok\n".repeat(30_000);
    file.write_all(prefix.as_bytes())
        .expect("failed to write prefix");
    file.write_all(&[0xff])
        .expect("failed to write invalid byte");
    file.flush().expect("failed to flush");

    let mut state =
        EditorState::new(EditorSession::open_initial_file(&path).expect("failed to open session"));
    let before = state.session.active_buffer().to_string();

    state.apply_input(InputAction::EnterInsert(InsertKind::Insert), 80, 24);
    state.apply_input(InputAction::InsertChar('x'), 80, 24);

    let msg = state.status_msg.as_deref().unwrap_or("");
    assert!(msg.contains("load failed"));
    assert_eq!(state.session.active_buffer().to_string(), before);

    let _ = fs::remove_file(path);
}

#[test]
fn visual_mode_tracks_anchor_and_cursor_selection() {
    let (mut state, _path) = scratch_state("abc\ndef\n");
    let id = state.session.active_id();
    state
        .views
        .get_mut(&id)
        .expect("missing view")
        .cursor
        .cursor = Pos::new(0, 1);

    state.apply_input(InputAction::SetMode(EditorMode::Visual), 80, 24);
    let (sel, mode) = state
        .active_visual_selection()
        .expect("visual selection should exist");
    assert_eq!(mode, VisualModeKind::Char);
    assert_eq!(sel.anchor, Pos::new(0, 1));
    assert_eq!(sel.cursor, Pos::new(0, 1));

    state.apply_input(
        InputAction::Motion {
            motion: Motion::Down,
            count: 1,
        },
        80,
        24,
    );
    let (sel, _) = state
        .active_visual_selection()
        .expect("visual selection should exist");
    assert_eq!(sel.anchor, Pos::new(0, 1));
    assert_eq!(sel.cursor.line, 1);

    state.apply_input(InputAction::SetMode(EditorMode::Normal), 80, 24);
    assert!(state.active_visual_selection().is_none());
}

#[test]
fn normal_mode_commands_handle_buffer_and_line_edges() {
    // (text, cursor, keys, buffer after, cursor after)
    let cases: &[(&str, Pos, &str, &str, Option<Pos>)] = &[
        // An empty buffer has nothing to move over, delete, paste or undo.
        ("", Pos::zero(), "G", "", Some(Pos::zero())),
        ("", Pos::zero(), "dd", "", Some(Pos::zero())),
        ("", Pos::zero(), "x", "", Some(Pos::zero())),
        ("", Pos::zero(), "p", "", Some(Pos::zero())),
        ("", Pos::zero(), "u", "", Some(Pos::zero())),
        ("", Pos::zero(), "J", "", Some(Pos::zero())),
        ("alpha\n", Pos::zero(), "J", "alpha\n", Some(Pos::zero())),
        // Empty lines.
        ("\nb\n", Pos::zero(), "x", "\nb\n", Some(Pos::zero())),
        ("\nb\n", Pos::zero(), "D", "\nb\n", Some(Pos::zero())),
        ("\nb\n", Pos::zero(), "ra", "\nb\n", Some(Pos::zero())),
        ("\nb\n", Pos::zero(), ">>", "\nb\n", None),
        // Nothing to repeat, undo or paste yet.
        ("abc\n", Pos::new(0, 1), ".", "abc\n", Some(Pos::new(0, 1))),
        ("abc\n", Pos::new(0, 1), "u", "abc\n", Some(Pos::new(0, 1))),
        ("abc\n", Pos::new(0, 1), "p", "abc\n", Some(Pos::new(0, 1))),
        // Counts that run past the end of the buffer stop at it. The empty line after a
        // trailing newline is a real line in Redox, so motions can land on it.
        (
            "a\nb\nc\n",
            Pos::zero(),
            "999j",
            "a\nb\nc\n",
            Some(Pos::new(3, 0)),
        ),
        (
            "a\nb\nc\n",
            Pos::new(1, 0),
            "5dd",
            "a\n",
            Some(Pos::new(1, 0)),
        ),
        (
            "a\nb\nc\n",
            Pos::new(1, 0),
            "dG",
            "a\n",
            Some(Pos::new(1, 0)),
        ),
        ("a\nb\nc\n", Pos::new(1, 0), "dgg", "c\n", Some(Pos::zero())),
        // The last line without a trailing newline.
        (
            "foo bar",
            Pos::new(0, 4),
            "dw",
            "foo ",
            Some(Pos::new(0, 3)),
        ),
        // `dw` on a line's last word stops at the line end, even before an empty line.
        (
            "baz\n\nqux\n",
            Pos::zero(),
            "dw",
            "\n\nqux\n",
            Some(Pos::zero()),
        ),
        ("abc", Pos::new(0, 2), "e", "abc", Some(Pos::new(0, 2))),
        ("a", Pos::zero(), "ob\u{1b}", "a\nb", Some(Pos::new(1, 0))),
        // Unicode case changes.
        ("émile\n", Pos::zero(), "~", "Émile\n", Some(Pos::new(0, 1))),
        // Text objects with nothing inside, no enclosing pair, or escaped delimiters.
        ("f()\n", Pos::new(0, 1), "ci(\u{1b}", "f()\n", None),
        (
            "abc\n",
            Pos::new(0, 1),
            "di(",
            "abc\n",
            Some(Pos::new(0, 1)),
        ),
        (
            "x = \"a\\\"b\";\n",
            Pos::new(0, 5),
            "di\"",
            "x = \"\";\n",
            Some(Pos::new(0, 5)),
        ),
    ];

    let mut failures = Vec::new();
    for &(text, cursor, keys, expected, expected_cursor) in cases {
        let (mut state, _path) = scratch_state(text);
        let id = state.session.active_id();
        state
            .views
            .get_mut(&id)
            .expect("missing view")
            .cursor
            .cursor = cursor;

        apply_keys(&mut state, keys);

        let actual = (
            state.session.active_buffer().to_string(),
            state.mode,
            expected_cursor.map(|_| state.active_cursor_pos()),
        );
        if actual != (expected.to_string(), EditorMode::Normal, expected_cursor) {
            failures.push(format!(
                "{keys:?} at {cursor:?} in {text:?}: got {actual:?}, expected {:?}",
                (expected, EditorMode::Normal, expected_cursor)
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn insert_mode_edits_handle_buffer_and_line_edges() {
    // (text, cursor, keys, buffer after, cursor after); `\u{8}` is Backspace, `\r` is Enter.
    let cases: &[(&str, Pos, &str, &str, Option<Pos>)] = &[
        ("abc", Pos::zero(), "i\u{8}\u{1b}", "abc", Some(Pos::zero())),
        ("a\nb", Pos::new(1, 0), "i\u{8}\u{1b}", "ab", None),
        (
            "abc",
            Pos::new(0, 2),
            "a\r\u{1b}",
            "abc\n",
            Some(Pos::new(1, 0)),
        ),
        ("", Pos::zero(), "ihi\u{1b}", "hi", Some(Pos::new(0, 1))),
        (
            "abc\n",
            Pos::new(0, 1),
            "ié\u{1b}",
            "aébc\n",
            Some(Pos::new(0, 1)),
        ),
    ];

    let mut failures = Vec::new();
    for &(text, cursor, keys, expected, expected_cursor) in cases {
        let (mut state, _path) = scratch_state(text);
        let id = state.session.active_id();
        state
            .views
            .get_mut(&id)
            .expect("missing view")
            .cursor
            .cursor = cursor;

        apply_keys(&mut state, keys);
        let edited = (
            state.session.active_buffer().to_string(),
            state.mode,
            expected_cursor.map(|_| state.active_cursor_pos()),
        );
        // A whole insert session undoes as one step.
        state.apply_input(InputAction::Undo, 80, 24);
        let undone = state.session.active_buffer().to_string();

        if edited != (expected.to_string(), EditorMode::Normal, expected_cursor) || undone != text {
            failures.push(format!(
                "{keys:?} at {cursor:?} in {text:?}: got {edited:?} then {undone:?} after undo"
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn close_removes_the_active_split_but_never_the_last_pane() {
    let (mut state, _path) = scratch_state("alpha\n");

    run_command(&mut state, "close");
    assert_eq!(state.panes().len(), 1);
    assert_eq!(
        state.status_msg.as_deref(),
        Some("cannot close the last split")
    );

    run_command(&mut state, "vsplit");
    assert_eq!(state.panes().len(), 2);
    run_command(&mut state, "close extra");
    assert_eq!(state.panes().len(), 2);
    assert_eq!(state.status_msg.as_deref(), Some("usage: close"));

    run_command(&mut state, "close");
    assert_eq!(state.panes().len(), 1);
    assert_eq!(state.session.active_buffer().to_string(), "alpha\n");
}

#[test]
fn visual_operators_fill_registers_and_leave_the_expected_mode() {
    // (text, cursor, mode, motion keys, operator, buffer, register, mode after, cursor after)
    let cases = [
        (
            "alpha\nbeta\n",
            Pos::new(0, 0),
            EditorMode::Visual,
            "lll",
            InputAction::YankSelectionPrivate,
            "alpha\nbeta\n",
            "alph",
            EditorMode::Normal,
            Some(Pos::new(0, 0)),
        ),
        (
            "alpha\n",
            Pos::new(0, 2),
            EditorMode::Visual,
            "",
            InputAction::YankSelectionPrivate,
            "alpha\n",
            "p",
            EditorMode::Normal,
            Some(Pos::new(0, 2)),
        ),
        (
            "alpha\n",
            Pos::new(0, 3),
            EditorMode::Visual,
            "hh",
            InputAction::DeleteSelectionPrivate,
            "aa\n",
            "lph",
            EditorMode::Normal,
            Some(Pos::new(0, 1)),
        ),
        (
            "one\ntwo\nthree\n",
            Pos::new(1, 1),
            EditorMode::VisualLine,
            "k",
            InputAction::YankSelectionSystem,
            "one\ntwo\nthree\n",
            "one\ntwo\n",
            EditorMode::Normal,
            Some(Pos::new(0, 1)),
        ),
        (
            "abcd\nefgh\n",
            Pos::new(1, 2),
            EditorMode::VisualBlock,
            "kh",
            InputAction::YankSelectionPrivate,
            "abcd\nefgh\n",
            "bc\nfg",
            EditorMode::Normal,
            Some(Pos::new(0, 1)),
        ),
        (
            "alpha\nbeta\n",
            Pos::new(0, 0),
            EditorMode::Visual,
            "ll",
            InputAction::ChangeSelectionPrivate,
            "ha\nbeta\n",
            "alp",
            EditorMode::Insert,
            Some(Pos::new(0, 0)),
        ),
        (
            "one\ntwo\nthree\n",
            Pos::new(0, 0),
            EditorMode::VisualLine,
            "j",
            InputAction::ChangeSelectionPrivate,
            "\nthree\n",
            "one\ntwo\n",
            EditorMode::Insert,
            Some(Pos::new(0, 0)),
        ),
        (
            "one\ntwo\nthree\nfour\n",
            Pos::new(0, 0),
            EditorMode::VisualLine,
            "jj",
            InputAction::DeleteSelectionPrivate,
            "four\n",
            "one\ntwo\nthree\n",
            EditorMode::Normal,
            None,
        ),
        (
            "abcd\nx\nefgh\n",
            Pos::new(0, 1),
            EditorMode::VisualBlock,
            "jjl",
            InputAction::YankSelectionPrivate,
            "abcd\nx\nefgh\n",
            "bc\n\nfg",
            EditorMode::Normal,
            Some(Pos::new(0, 1)),
        ),
        (
            "abcd\nefgh\nijkl\n",
            Pos::new(0, 1),
            EditorMode::VisualBlock,
            "jjl",
            InputAction::ChangeSelectionPrivate,
            "ad\neh\nil\n",
            "bc\nfg\njk",
            EditorMode::Insert,
            Some(Pos::new(0, 1)),
        ),
        (
            "alpha\nbeta\n",
            Pos::new(0, 0),
            EditorMode::Visual,
            "ll",
            InputAction::DeleteSelectionNoYank,
            "ha\nbeta\n",
            "keep",
            EditorMode::Normal,
            None,
        ),
    ];

    for (text, cursor, mode, keys, operator, buffer, register, mode_after, cursor_after) in cases {
        let label = format!("{mode:?} {keys:?} {operator:?} on {text:?}");
        let (mut state, _path) = scratch_state(text);
        state.private_register = "keep".to_string();
        let id = state.session.active_id();
        state
            .views
            .get_mut(&id)
            .expect("missing view")
            .cursor
            .cursor = cursor;
        state.apply_input(InputAction::SetMode(mode), 80, 24);
        apply_keys(&mut state, keys);
        let yanking = matches!(
            operator,
            InputAction::YankSelectionPrivate | InputAction::YankSelectionSystem
        );
        let to_system_clipboard = operator == InputAction::YankSelectionSystem;

        state.apply_input(operator, 80, 24);

        assert_eq!(state.session.active_buffer().to_string(), buffer, "{label}");
        assert_eq!(state.private_register, register, "{label}");
        assert_eq!(state.mode, mode_after, "{label}");
        if let Some(cursor_after) = cursor_after {
            assert_eq!(state.active_cursor_pos(), cursor_after, "{label}");
        }
        assert_eq!(
            state.take_pending_system_clipboard().as_deref(),
            to_system_clipboard.then_some(register),
            "{label}"
        );
        assert_eq!(state.one_shot_highlight().is_some(), yanking, "{label}");
        assert!(state.status_msg.is_none(), "{label}");
    }
}

#[test]
fn text_object_delete_inner_word_cuts_current_word() {
    let (mut state, _path) = scratch_state("alpha beta gamma\n");
    let id = state.session.active_id();
    state
        .views
        .get_mut(&id)
        .expect("missing view")
        .cursor
        .cursor = Pos::new(0, 7);

    state.apply_input(
        InputAction::OperateTarget {
            operator: TextObjectOperator::Delete,
            target: OperatorTarget::TextObject(TextObjectSpec {
                scope: TextObjectScope::Inner,
                kind: TextObjectKind::Word,
                count: 1,
            }),
        },
        80,
        24,
    );

    assert_eq!(state.private_register, "beta");
    assert_eq!(state.session.active_buffer().to_string(), "alpha  gamma\n");
    assert_eq!(state.mode, EditorMode::Normal);
}

#[test]
fn text_object_change_inner_parentheses_can_jump_to_same_line_pair() {
    let (mut state, _path) = scratch_state("let value = foo(bar);\n");
    let id = state.session.active_id();
    state
        .views
        .get_mut(&id)
        .expect("missing view")
        .cursor
        .cursor = Pos::new(0, 4);

    state.apply_input(
        InputAction::OperateTarget {
            operator: TextObjectOperator::Change,
            target: OperatorTarget::TextObject(TextObjectSpec {
                scope: TextObjectScope::Inner,
                kind: TextObjectKind::Delimiter(DelimiterKind::Parentheses),
                count: 1,
            }),
        },
        80,
        24,
    );

    assert_eq!(state.private_register, "bar");
    assert_eq!(
        state.session.active_buffer().to_string(),
        "let value = foo();\n"
    );
    assert_eq!(state.mode, EditorMode::Insert);
    assert_eq!(state.active_cursor_pos(), Pos::new(0, 16));
}

#[test]
fn visual_text_object_inner_word_selects_the_blanks_under_the_cursor() {
    let (mut state, _path) = scratch_state("alpha  beta\n");
    let id = state.session.active_id();
    state
        .views
        .get_mut(&id)
        .expect("missing view")
        .cursor
        .cursor = Pos::new(0, 5);

    state.apply_input(InputAction::SetMode(EditorMode::Visual), 80, 24);
    state.apply_input(
        InputAction::OperateTarget {
            operator: TextObjectOperator::Select,
            target: OperatorTarget::TextObject(TextObjectSpec {
                scope: TextObjectScope::Inner,
                kind: TextObjectKind::Word,
                count: 1,
            }),
        },
        80,
        24,
    );

    let (selection, mode) = state.active_visual_selection().expect("visual selection");
    assert_eq!(mode, VisualModeKind::Char);
    assert_eq!(selection.anchor, Pos::new(0, 5));
    assert_eq!(selection.cursor, Pos::new(0, 6));
    assert_eq!(
        state
            .session
            .active_buffer()
            .visual_selection_text(selection, mode),
        "  "
    );
}

#[test]
fn visual_text_object_inner_paragraph_switches_to_linewise_selection() {
    let (mut state, _path) = scratch_state("zero\n\none\ntwo\n\nthree\n");
    let id = state.session.active_id();
    state
        .views
        .get_mut(&id)
        .expect("missing view")
        .cursor
        .cursor = Pos::new(2, 1);

    state.apply_input(InputAction::SetMode(EditorMode::Visual), 80, 24);
    state.apply_input(
        InputAction::OperateTarget {
            operator: TextObjectOperator::Select,
            target: OperatorTarget::TextObject(TextObjectSpec {
                scope: TextObjectScope::Inner,
                kind: TextObjectKind::Paragraph,
                count: 1,
            }),
        },
        80,
        24,
    );

    let (selection, mode) = state.active_visual_selection().expect("visual selection");
    assert_eq!(mode, VisualModeKind::Line);
    assert_eq!(selection.anchor, Pos::new(2, 0));
    assert_eq!(selection.cursor, Pos::new(3, 0));
    assert_eq!(
        state
            .session
            .active_buffer()
            .visual_selection_text(selection, mode),
        "one\ntwo\n"
    );
}

#[test]
fn visual_text_object_selection_forces_full_load_before_resolving() {
    let text = large_text(8500);
    let (mut state, _path) = scratch_state(&text);
    assert_eq!(
        state.session.active_buffer_load_status().phase,
        BufferLoadPhase::Loading
    );

    state.apply_input(InputAction::SetMode(EditorMode::Visual), 80, 24);
    state.apply_input(
        InputAction::OperateTarget {
            operator: TextObjectOperator::Select,
            target: OperatorTarget::TextObject(TextObjectSpec {
                scope: TextObjectScope::Inner,
                kind: TextObjectKind::Paragraph,
                count: 1,
            }),
        },
        80,
        24,
    );

    assert_eq!(
        state.session.active_buffer_load_status().phase,
        BufferLoadPhase::Complete
    );
}

#[test]
fn visual_block_delete_private_removes_fully_covered_lines() {
    let (mut state, _path) = scratch_state("{\nalpha\nbeta\n}\n");
    let id = state.session.active_id();
    state
        .views
        .get_mut(&id)
        .expect("missing view")
        .cursor
        .cursor = Pos::new(1, 0);

    state.apply_input(InputAction::SetMode(EditorMode::VisualBlock), 80, 24);
    state
        .views
        .get_mut(&id)
        .expect("missing view")
        .cursor
        .cursor = Pos::new(2, 8);
    state.apply_input(InputAction::DeleteSelectionPrivate, 80, 24);

    assert_eq!(state.private_register, "alpha\nbeta");
    assert_eq!(state.session.active_buffer().to_string(), "{\n}\n");
    assert_eq!(state.mode, EditorMode::Normal);
}

#[test]
fn normal_x_deletes_char_without_modifying_private_register() {
    let (mut state, _path) = scratch_state("alpha\n");
    state.private_register = "keep".to_string();

    let id = state.session.active_id();
    state
        .views
        .get_mut(&id)
        .expect("missing view")
        .cursor
        .cursor = Pos::new(0, 1);

    state.apply_input(InputAction::DeleteCharNoYank, 80, 24);

    assert_eq!(state.session.active_buffer().to_string(), "apha\n");
    assert_eq!(state.private_register, "keep");
    assert!(state.status_msg.is_none());
}

#[test]
fn normal_j_joins_line_below_and_preserves_cursor() {
    let (mut state, _path) = scratch_state("alpha\n    beta\ngamma\n");
    let id = state.session.active_id();
    state
        .views
        .get_mut(&id)
        .expect("missing view")
        .cursor
        .cursor = Pos::new(0, 2);

    state.apply_input(InputAction::JoinLineBelow, 80, 24);

    assert_eq!(
        state.session.active_buffer().to_string(),
        "alpha beta\ngamma\n"
    );
    assert_eq!(
        state.views.get(&id).expect("missing view").cursor.cursor,
        Pos::new(0, 2)
    );

    state.apply_input(InputAction::Undo, 80, 24);
    assert_eq!(
        state.session.active_buffer().to_string(),
        "alpha\n    beta\ngamma\n"
    );
}

#[test]
fn pasting_a_register_keeps_its_shape() {
    // (text, yank from, yank mode, yank motion, paste at, paste key, buffer after, cursor after)
    type Case = (
        &'static str,
        Pos,
        EditorMode,
        &'static str,
        Pos,
        &'static str,
        &'static str,
        Pos,
    );
    let cases: &[Case] = &[
        (
            "abc\n",
            Pos::zero(),
            EditorMode::Visual,
            "",
            Pos::new(0, 2),
            "P",
            "abac\n",
            Pos::new(0, 3),
        ),
        // Blocks go back into the same columns on successive lines.
        (
            "abc\ndef\n",
            Pos::zero(),
            EditorMode::VisualBlock,
            "j",
            Pos::new(0, 1),
            "p",
            "abac\ndedf\n",
            Pos::new(0, 2),
        ),
        // Short lines are padded to the column, and the block can run past the last line.
        (
            "ab\ncd\n",
            Pos::zero(),
            EditorMode::VisualBlock,
            "jl",
            Pos::new(1, 1),
            "P",
            "ab\ncabd\n cd",
            Pos::new(1, 1),
        ),
        // A line too short for the yanked block leaves an empty row in place.
        (
            "abcd\nx\nefgh\n",
            Pos::new(0, 1),
            EditorMode::VisualBlock,
            "jjl",
            Pos::new(0, 3),
            "p",
            "abcdbc\nx\nefghfg\n",
            Pos::new(0, 4),
        ),
    ];

    let mut failures = Vec::new();
    for &(text, yank_from, mode, motion, paste_at, paste, expected, expected_cursor) in cases {
        let (mut state, _path) = scratch_state(text);
        let id = state.session.active_id();
        state
            .views
            .get_mut(&id)
            .expect("missing view")
            .cursor
            .cursor = yank_from;
        state.apply_input(InputAction::SetMode(mode), 80, 24);
        apply_keys(&mut state, &format!("{motion}y"));
        state
            .views
            .get_mut(&id)
            .expect("missing view")
            .cursor
            .cursor = paste_at;

        apply_keys(&mut state, paste);

        let actual = (
            state.session.active_buffer().to_string(),
            state.active_cursor_pos(),
        );
        if actual != (expected.to_string(), expected_cursor) {
            failures.push(format!(
                "{mode:?} {motion:?} then {paste:?} at {paste_at:?} in {text:?}: got {actual:?}"
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn normal_mode_dd_cuts_current_line() {
    let (mut state, _path) = scratch_state("one\ntwo\nthree\n");
    let id = state.session.active_id();
    state
        .views
        .get_mut(&id)
        .expect("missing view")
        .cursor
        .cursor = Pos::new(1, 1);

    state.apply_input(InputAction::DeleteCurrentLinePrivate { count: 1 }, 80, 24);

    assert_eq!(state.private_register, "two\n");
    assert_eq!(state.session.active_buffer().to_string(), "one\nthree\n");
    assert_eq!(state.active_cursor_pos(), Pos::new(1, 0));
}

#[test]
fn normal_mode_yy_yanks_current_line_and_starts_highlight() {
    let (mut state, _path) = scratch_state("one\ntwo\nthree\n");
    let id = state.session.active_id();
    state
        .views
        .get_mut(&id)
        .expect("missing view")
        .cursor
        .cursor = Pos::new(1, 1);

    state.apply_input(InputAction::YankCurrentLinePrivate { count: 1 }, 80, 24);

    assert_eq!(state.private_register, "two\n");
    assert_eq!(state.active_cursor_pos(), Pos::new(1, 1));
    assert!(state.status_msg.is_none());
    assert_eq!(
        state.one_shot_highlight().map(|highlight| (
            highlight.selection,
            highlight.mode,
            highlight.elapsed
        )),
        Some((
            Selection::new(Pos::new(1, 0), Pos::new(1, 0)),
            VisualModeKind::Line,
            Duration::ZERO,
        ))
    );
}

#[test]
fn jump_highlight_follows_and_centers_large_motions() {
    let (mut state, _path) = scratch_state(&"alpha beta\n".repeat(40));
    let viewport_height = 8;
    for (motion, count, expected_line) in [
        (Motion::Down, 1, None),
        (Motion::Down, 8, Some(9)),
        (Motion::Up, 1, None),
        (Motion::FileEnd, 1, Some(40)),
        (Motion::FileStart, 1, Some(0)),
        (Motion::LineNumber, 2, Some(1)),
    ] {
        state.apply_input(InputAction::Motion { motion, count }, 80, viewport_height);
        assert_eq!(
            state
                .one_shot_highlight()
                .map(|highlight| (highlight.kind, highlight.selection.cursor.line)),
            expected_line.map(|line| (HighlightKind::Jump, line)),
        );
        if let Some(line) = expected_line {
            assert_eq!(
                state.views[&state.session.active_id()]
                    .cursor
                    .scroll_y_lines,
                line.saturating_sub((viewport_height - STATUS_BAR_HEIGHT_ROWS) / 2),
            );
        }
    }
}

#[test]
fn one_shot_highlight_is_scoped_to_its_buffer() {
    let path_a = temp_file_path("one_shot_highlight_buffer_a");
    let path_b = temp_file_path("one_shot_highlight_buffer_b");
    let mut state = state_with_text(path_a.clone(), "one\ntwo\n");
    fs::write(&path_b, "alpha\nbeta\n").expect("failed to write test file");

    let id_a = state.session.active_id();
    state.apply_input(InputAction::YankCurrentLinePrivate { count: 1 }, 80, 24);
    let expected = Some((
        Selection::new(Pos::new(0, 0), Pos::new(0, 0)),
        VisualModeKind::Line,
        Duration::ZERO,
    ));
    assert_eq!(
        state.one_shot_highlight().map(|highlight| (
            highlight.selection,
            highlight.mode,
            highlight.elapsed
        )),
        expected
    );

    run_command(&mut state, &format!("e {}", path_b.display()));
    let id_b = state.session.active_id();
    assert_ne!(id_a, id_b);
    assert_eq!(
        state.one_shot_highlight().map(|highlight| (
            highlight.selection,
            highlight.mode,
            highlight.elapsed
        )),
        None
    );

    let expiry =
        state.one_shot_highlight.unwrap().started_at + state.one_shot_highlight.unwrap().duration;
    state.advance_one_shot_highlight(expiry);
    run_command(&mut state, "bp");
    assert_eq!(state.session.active_id(), id_a);
    assert!(state.one_shot_highlight().is_none());

    let _ = fs::remove_file(path_a);
    let _ = fs::remove_file(path_b);
}

#[test]
fn repeat_search_does_not_reuse_active_match_positions_across_buffers() {
    let path_a = temp_file_path("search_state_buffer_a");
    let path_b = temp_file_path("search_state_buffer_b");
    let mut state = state_with_text(path_a.clone(), "alpha beta gamma beta\n");
    fs::write(&path_b, "beta gamma beta\n").expect("failed to write test file");

    let id_a = state.session.active_id();
    state
        .views
        .get_mut(&id_a)
        .expect("missing view for buffer A")
        .cursor
        .cursor = Pos::new(0, 7);

    state.apply_input(InputAction::EnterSearch, 80, 24);
    for ch in "beta".chars() {
        state.apply_input(InputAction::SearchChar(ch), 80, 24);
    }
    state.apply_input(InputAction::SearchEnter, 80, 24);
    assert_eq!(state.active_cursor_pos(), Pos::new(0, 17));

    run_command(&mut state, &format!("e {}", path_b.display()));
    let id_b = state.session.active_id();
    assert_ne!(id_a, id_b);
    state
        .views
        .get_mut(&id_b)
        .expect("missing view for buffer B")
        .cursor
        .cursor = Pos::new(0, 1);

    state.apply_input(InputAction::RepeatSearch { forward: true }, 80, 24);
    assert_eq!(state.active_cursor_pos(), Pos::new(0, 11));

    let _ = fs::remove_file(path_a);
    let _ = fs::remove_file(path_b);
}

#[test]
fn normal_mode_cc_preserves_current_line_indent() {
    let (mut state, _path) = scratch_state("one\n\ttwo\nthree\n");
    let id = state.session.active_id();
    state
        .views
        .get_mut(&id)
        .expect("missing view")
        .cursor
        .cursor = Pos::new(1, 2);

    state.apply_input(InputAction::ChangeCurrentLinePrivate { count: 1 }, 80, 24);

    assert_eq!(state.private_register, "\ttwo\n");
    assert_eq!(
        state.session.active_buffer().to_string(),
        "one\n\t\nthree\n"
    );
    assert_eq!(state.mode, EditorMode::Insert);
    assert_eq!(state.active_cursor_pos(), Pos::new(1, 1));
}

#[test]
fn insert_enter_uses_tree_sitter_smart_indent() {
    let path = temp_file_path("smart_enter").with_extension("rs");
    let mut state = state_with_text(path.clone(), "fn main() {");
    let id = state.session.active_id();
    state
        .views
        .get_mut(&id)
        .expect("missing view")
        .cursor
        .cursor = Pos::new(0, 11);
    state.apply_input(InputAction::EnterInsert(InsertKind::AppendLineEnd), 80, 24);

    state.apply_input(InputAction::Enter, 80, 24);

    assert_eq!(
        state.session.active_buffer().to_string(),
        "fn main() {\n    "
    );
    assert_eq!(state.active_cursor_pos(), Pos::new(1, 4));
    let _ = fs::remove_file(path);
}

#[test]
fn insert_enter_splits_paired_delimiters_with_smart_indent() {
    let cases = [
        (
            "html_tag",
            "html",
            "<div></div>",
            Pos::new(0, 5),
            InsertKind::Insert,
            "<div>\n    \n</div>",
        ),
        (
            "jsx_tag",
            "jsx",
            "const view = <Panel></Panel>",
            Pos::new(0, 20),
            InsertKind::Insert,
            "const view = <Panel>\n    \n</Panel>",
        ),
        (
            "closing",
            "rs",
            "fn main() {}",
            Pos::new(0, 11),
            InsertKind::Insert,
            "fn main() {\n    \n}",
        ),
        (
            "angle",
            "html",
            "<>",
            Pos::new(0, 0),
            InsertKind::Append,
            "<\n    \n>",
        ),
        (
            "quotes",
            "rs",
            "let text = \"\";",
            Pos::new(0, 11),
            InsertKind::Append,
            "let text = \"\n    \n\";",
        ),
        (
            "backticks",
            "md",
            "``",
            Pos::new(0, 0),
            InsertKind::Append,
            "`\n    \n`",
        ),
    ];

    for (case_name, extension, initial_text, initial_cursor, insert_kind, expected_text) in cases {
        let path = temp_file_path(&format!("smart_enter_{case_name}")).with_extension(extension);
        let mut state = state_with_text(path.clone(), initial_text);
        let buffer_id = state.session.active_id();
        state
            .views
            .get_mut(&buffer_id)
            .expect("missing view")
            .cursor
            .cursor = initial_cursor;
        state.apply_input(InputAction::EnterInsert(insert_kind), 80, 24);

        state.apply_input(InputAction::Enter, 80, 24);

        assert_eq!(
            state.session.active_buffer().to_string(),
            expected_text,
            "{case_name}"
        );
        assert_eq!(state.active_cursor_pos(), Pos::new(1, 4), "{case_name}");

        let _ = fs::remove_file(path);
    }
}
#[test]
fn normal_mode_o_and_shift_o_indent_between_delimiters() {
    let path = temp_file_path("smart_open_line").with_extension("rs");
    let mut state = state_with_text(path.clone(), "fn main() {\n}\n");
    let id = state.session.active_id();
    state
        .views
        .get_mut(&id)
        .expect("missing view")
        .cursor
        .cursor = Pos::new(0, 0);

    state.apply_input(InputAction::OpenLineBelow, 80, 24);
    assert_eq!(
        state.session.active_buffer().to_string(),
        "fn main() {\n    \n}\n"
    );
    assert_eq!(state.active_cursor_pos(), Pos::new(1, 4));

    state.apply_input(InputAction::SetMode(EditorMode::Normal), 80, 24);
    state
        .views
        .get_mut(&id)
        .expect("missing view")
        .cursor
        .cursor = Pos::new(2, 0);
    state.apply_input(InputAction::OpenLineAbove, 80, 24);
    assert_eq!(
        state.session.active_buffer().to_string(),
        "fn main() {\n    \n    \n}\n"
    );
    assert_eq!(state.active_cursor_pos(), Pos::new(2, 4));

    let _ = fs::remove_file(path);
}

#[test]
fn markdown_enter_and_open_line_continue_list_indentation() {
    let path = temp_file_path("smart_markdown").with_extension("md");
    let mut state = state_with_text(path.clone(), "- item");
    let id = state.session.active_id();
    state
        .views
        .get_mut(&id)
        .expect("missing view")
        .cursor
        .cursor = Pos::new(0, 6);
    state.apply_input(InputAction::EnterInsert(InsertKind::AppendLineEnd), 80, 24);

    state.apply_input(InputAction::Enter, 80, 24);
    assert_eq!(state.session.active_buffer().to_string(), "- item\n  ");
    assert_eq!(state.active_cursor_pos(), Pos::new(1, 2));

    state.apply_input(InputAction::SetMode(EditorMode::Normal), 80, 24);
    state
        .views
        .get_mut(&id)
        .expect("missing view")
        .cursor
        .cursor = Pos::new(0, 0);
    state.apply_input(InputAction::OpenLineBelow, 80, 24);
    assert_eq!(state.session.active_buffer().to_string(), "- item\n  \n  ");
    assert_eq!(state.active_cursor_pos(), Pos::new(1, 2));

    let _ = fs::remove_file(path);
}

#[test]
fn smart_indent_does_not_skip_over_blank_lines() {
    let path = temp_file_path("smart_indent_blank").with_extension("rs");
    let mut state = state_with_text(path.clone(), "fn main() {\n\tcall();\n\n");
    let id = state.session.active_id();
    state
        .views
        .get_mut(&id)
        .expect("missing view")
        .cursor
        .cursor = Pos::new(2, 0);
    state.apply_input(InputAction::EnterInsert(InsertKind::AppendLineEnd), 80, 24);

    state.apply_input(InputAction::Enter, 80, 24);

    assert_eq!(
        state.session.active_buffer().to_string(),
        "fn main() {\n\tcall();\n\n\n"
    );
    assert_eq!(state.active_cursor_pos(), Pos::new(3, 0));

    let _ = fs::remove_file(path);
}

#[test]
fn smart_indent_floors_partial_tab_widths() {
    let path = temp_file_path("smart_indent_floor").with_extension("rs");
    let mut state = state_with_text(path.clone(), "\t  if ready {");
    let id = state.session.active_id();
    state
        .views
        .get_mut(&id)
        .expect("missing view")
        .cursor
        .cursor = Pos::new(0, 13);
    state.apply_input(InputAction::EnterInsert(InsertKind::AppendLineEnd), 80, 24);

    state.apply_input(InputAction::Enter, 80, 24);

    assert_eq!(
        state.session.active_buffer().to_string(),
        "\t  if ready {\n        "
    );
    assert_eq!(state.active_cursor_pos(), Pos::new(1, 8));

    let _ = fs::remove_file(path);
}

#[test]
fn markdown_list_indent_survives_consecutive_enters_and_wrapped_lines() {
    for (initial, expected, width) in [
        ("    - item|", "    - item\n      |", 6),
        (
            "- item\n  wrapped|\n- next",
            "- item\n  wrapped\n  |\n- next",
            2,
        ),
        (
            "- Command line: `command_line.border`, `command_line.title`,\n  `command_line.text`, `command_line.prompt`, `command_line.ghost`,  | `command_line.error`, `command_line.inactive_title`\n- Which-key: `which_key.background`, `which_key.edge`, `which_key.prefix`,",
            "- Command line: `command_line.border`, `command_line.title`,\n  `command_line.text`, `command_line.prompt`, `command_line.ghost`,  \n  | `command_line.error`, `command_line.inactive_title`\n- Which-key: `which_key.background`, `which_key.edge`, `which_key.prefix`,",
            2,
        ),
        ("-   item|", "-   item\n    |", 4),
        ("12.  item|", "12.  item\n     |", 5),
        ("-\titem|", "-\titem\n     |", 5),
        ("> - item|", "> - item\n    |", 4),
        ("- item\n  |", "- item\n  \n  |", 2),
        ("- item\n|", "- item\n\n|", 0),
        ("```\n- item|\n```", "```\n- item\n|\n```", 0),
        ("```rs\nfn main() {|", "```rs\nfn main() {\n    |", 4),
        ("`code`|", "`code`\n|", 0),
    ] {
        let path = temp_file_path("markdown_repeated_enter").with_extension("md");
        let text = initial.replace('|', "");
        let mut state = state_with_text(path.clone(), &text);
        state.apply_input(InputAction::EnterInsert(InsertKind::Insert), 80, 24);
        state.with_active_buffer_view_mut(|buffer, view| {
            view.cursor.cursor =
                buffer.char_to_pos(initial.split_once('|').unwrap().0.chars().count());
        });
        state.apply_input(InputAction::Enter, 80, 24);
        assert_eq!(
            state.session.active_buffer().to_string(),
            expected.replace('|', ""),
            "{initial}"
        );
        assert_eq!(state.active_cursor_pos().col, width, "{initial}");

        for character in "continuation".chars() {
            state.apply_input(InputAction::InsertChar(character), 80, 24);
        }
        state.apply_input(InputAction::Enter, 80, 24);
        assert_eq!(
            state.active_cursor_pos().col,
            width,
            "second Enter: {initial}"
        );
        state.apply_input(InputAction::Enter, 80, 24);
        assert_eq!(
            state.active_cursor_pos().col,
            width,
            "blank Enter: {initial}"
        );

        state.apply_input(InputAction::SetMode(EditorMode::Normal), 80, 24);
        state.apply_input(InputAction::Undo, 80, 24);
        assert_eq!(
            state.session.active_buffer().to_string(),
            text,
            "undo: {initial}"
        );
        let _ = fs::remove_file(path);
    }
}

#[test]
fn insert_enter_continues_comments_without_commenting_strings_or_code() {
    for (extension, initial, expected) in [
        ("rs", "    // note|", "    // note\n    // |"),
        ("rs", "/// café|", "/// café\n/// |"),
        ("rs", "//! docs|", "//! docs\n//! |"),
        (
            "rs",
            "let value = 1; // note|",
            "let value = 1; // note\n// |",
        ),
        ("rs", "// first|second", "// first\n// |second"),
        ("py", "  # note|", "  # note\n  # |"),
        ("toml", "# note|", "# note\n# |"),
        ("yaml", "# note|", "# note\n# |"),
        ("lua", "-- note|", "-- note\n-- |"),
        ("sql", "  -- note|", "  -- note\n  -- |"),
        ("sh", "\t# note|", "\t# note\n\t# |"),
        ("ini", ";; note|", ";; note\n;; |"),
        ("java", "// note|", "// note\n// |"),
        ("go", "// note|", "// note\n// |"),
        ("cpp", "// note|", "// note\n// |"),
        ("js", "// note|", "// note\n// |"),
        ("tsx", "// note|", "// note\n// |"),
        ("sql", "--[[ note|", "--[[ note\n-- |"),
        ("c", "/* note|", "/* note\n * |"),
        ("rs", "/**|*/", "/**\n * |\n */"),
        ("css", "/*\n * body|*/", "/*\n * body\n * |\n */"),
        (
            "css",
            "/* note\n * more|\n */",
            "/* note\n * more\n * |\n */",
        ),
        ("html", "<!-- note| -->", "<!-- note\n|\n -->"),
        ("md", "<!-- note|-->", "<!-- note\n|\n-->"),
        ("lua", "--[[ note| ]]", "--[[ note\n|\n ]]"),
        ("lua", "--[[ note|", "--[[ note\n|"),
        ("c", "/* note */|", "/* note */\n|"),
        (
            "rs",
            "let text = \"// note|\";",
            "let text = \"// note\n|\";",
        ),
        (
            "rs",
            "let text = r#\"\n// note|\n\"#;",
            "let text = r#\"\n// note\n|\n\"#;",
        ),
        (
            "py",
            "text = \"\"\"\n# note|\n\"\"\"",
            "text = \"\"\"\n# note\n|\n\"\"\"",
        ),
        ("md", "# heading|", "# heading\n|"),
        ("txt", "  text|", "  text\n  |"),
    ] {
        let path = temp_file_path("comment_enter").with_extension(extension);
        let text = initial.replace('|', "");
        let mut state = state_with_text(path.clone(), &text);
        state.apply_input(InputAction::EnterInsert(InsertKind::Insert), 80, 24);
        state.with_active_buffer_view_mut(|buffer, view| {
            view.cursor.cursor =
                buffer.char_to_pos(initial.split_once('|').unwrap().0.chars().count());
        });
        state.apply_input(InputAction::Enter, 80, 24);
        let expected_text = expected.replace('|', "");
        assert_eq!(
            state.session.active_buffer().to_string(),
            expected_text,
            "{extension}: {initial}"
        );
        assert_eq!(
            state.active_cursor_pos(),
            TextBuffer::from_text(&expected_text)
                .char_to_pos(expected.split_once('|').unwrap().0.chars().count()),
            "{extension}: {initial}",
        );
        for character in "continued".chars() {
            state.apply_input(InputAction::InsertChar(character), 80, 24);
        }
        state.apply_input(InputAction::Enter, 80, 24);
        let prefix = expected
            .split_once('|')
            .unwrap()
            .0
            .rsplit('\n')
            .next()
            .unwrap();
        assert!(
            state
                .session
                .active_buffer()
                .line_string(state.active_cursor_pos().line)
                .starts_with(prefix),
            "repeat: {initial}"
        );
        assert_eq!(
            state.active_cursor_pos().col,
            prefix.chars().count(),
            "repeat: {initial}"
        );
        state.apply_input(InputAction::SetMode(EditorMode::Normal), 80, 24);
        state.apply_input(InputAction::Undo, 80, 24);
        assert_eq!(
            state.session.active_buffer().to_string(),
            text,
            "undo: {initial}"
        );
        let _ = fs::remove_file(path);
    }
}

#[test]
fn visual_shift_j_and_k_move_selected_lines() {
    let (mut state, _path) = scratch_state("one\ntwo\nthree\nfour\n");
    let id = state.session.active_id();
    state
        .views
        .get_mut(&id)
        .expect("missing view")
        .cursor
        .cursor = Pos::new(1, 0);
    state.apply_input(InputAction::SetMode(EditorMode::VisualLine), 80, 24);
    state.apply_input(
        InputAction::Motion {
            motion: Motion::Down,
            count: 1,
        },
        80,
        24,
    );

    state.apply_input(InputAction::MoveVisualSelectionDown { count: 1 }, 80, 24);
    assert_eq!(
        state.session.active_buffer().to_string(),
        "one\nfour\ntwo\nthree\n"
    );
    state.apply_input(InputAction::MoveVisualSelectionUp { count: 1 }, 80, 24);
    assert_eq!(
        state.session.active_buffer().to_string(),
        "one\ntwo\nthree\nfour\n"
    );
}

#[test]
fn visual_move_reindents_line_for_new_tree_sitter_scope() {
    let path = temp_file_path("visual_move_smart_indent").with_extension("rs");
    let mut state = state_with_text(path.clone(), "fn main() {\n\tcall();\n}\nlet x = 1;\n");
    let id = state.session.active_id();
    state
        .views
        .get_mut(&id)
        .expect("missing view")
        .cursor
        .cursor = Pos::new(3, 0);
    state.apply_input(InputAction::SetMode(EditorMode::VisualLine), 80, 24);

    state.apply_input(InputAction::MoveVisualSelectionUp { count: 1 }, 80, 24);
    assert_eq!(
        state.session.active_buffer().to_string(),
        "fn main() {\n\tcall();\n    let x = 1;\n}\n"
    );

    state.apply_input(InputAction::MoveVisualSelectionDown { count: 1 }, 80, 24);
    assert_eq!(
        state.session.active_buffer().to_string(),
        "fn main() {\n\tcall();\n}\nlet x = 1;\n"
    );

    let _ = fs::remove_file(path);
}

#[test]
fn visual_line_moves_preserve_eof_boundaries() {
    let cases = [
        (
            "last_up",
            "one\ntwo",
            Pos::new(1, 0),
            InputAction::MoveVisualSelectionUp { count: 1 },
            "two\none",
        ),
        (
            "second_last_down",
            "one\ntwo",
            Pos::new(0, 0),
            InputAction::MoveVisualSelectionDown { count: 1 },
            "two\none",
        ),
        (
            "newline_only_last",
            "one\ntwo\n",
            Pos::new(1, 0),
            InputAction::MoveVisualSelectionDown { count: 1 },
            "one\n\ntwo",
        ),
    ];

    for (case_name, initial_text, initial_cursor, action, expected_text) in cases {
        let path = temp_file_path(&format!("visual_move_{case_name}"));
        let mut state = state_with_text(path.clone(), initial_text);
        let buffer_id = state.session.active_id();
        state
            .views
            .get_mut(&buffer_id)
            .expect("missing view")
            .cursor
            .cursor = initial_cursor;

        state.apply_input(InputAction::SetMode(EditorMode::VisualLine), 80, 24);
        state.apply_input(action, 80, 24);

        assert_eq!(
            state.session.active_buffer().to_string(),
            expected_text,
            "{case_name}"
        );

        let _ = fs::remove_file(path);
    }
}
#[test]
fn visual_tab_and_shift_tab_indent_and_outdent_selection() {
    for mode in [
        EditorMode::Visual,
        EditorMode::VisualLine,
        EditorMode::VisualBlock,
    ] {
        let (mut state, _path) = scratch_state("one\ntwo\n");
        state.apply_input(InputAction::SetMode(mode), 80, 24);
        apply_keys(&mut state, "j");

        state.apply_input(InputAction::IndentVisualSelection { count: 1 }, 80, 24);
        assert_eq!(
            state.session.active_buffer().to_string(),
            "    one\n    two\n",
            "{mode:?}"
        );

        state.apply_input(InputAction::OutdentVisualSelection { count: 1 }, 80, 24);
        assert_eq!(
            state.session.active_buffer().to_string(),
            "one\ntwo\n",
            "{mode:?}"
        );
    }
}

#[test]
fn case_operators_change_motions_text_objects_lines_and_selections() {
    let path = temp_file_path("case_operators");
    let original = "hello World\nsecond Line\n";
    for (keys, expected, cursor) in [
        ("wgUiw", "hello WORLD\nsecond Line\n", Pos::new(0, 6)),
        ("$gub", "hello world\nsecond Line\n", Pos::new(0, 6)),
        ("lgUe", "hELLO World\nsecond Line\n", Pos::new(0, 1)),
        ("lgUU", "HELLO WORLD\nsecond Line\n", Pos::new(0, 1)),
        ("gUgU", "HELLO WORLD\nsecond Line\n", Pos::new(0, 0)),
        ("guu", "hello world\nsecond Line\n", Pos::new(0, 0)),
        ("2gUU", "HELLO WORLD\nSECOND LINE\n", Pos::new(0, 0)),
        ("jlgUk", "HELLO WORLD\nSECOND LINE\n", Pos::new(0, 0)),
        ("gUiwj.", "HELLO World\nSECOND Line\n", Pos::new(1, 0)),
        ("vlU", "HEllo World\nsecond Line\n", Pos::new(0, 0)),
        ("wveu", "hello world\nsecond Line\n", Pos::new(0, 6)),
        ("Vju", "hello world\nsecond line\n", Pos::new(0, 0)),
    ] {
        let mut state = state_with_text(path.clone(), original);
        apply_keys(&mut state, keys);
        assert_eq!(
            state.session.active_buffer().to_string(),
            expected,
            "{keys}"
        );
        assert_eq!(state.active_cursor_pos(), cursor, "{keys}");
        assert_eq!(state.mode, EditorMode::Normal, "{keys}");
    }

    let mut state = state_with_text(path.clone(), original);
    apply_keys(&mut state, "gUiwu");
    assert_eq!(state.session.active_buffer().to_string(), original);
    let _ = fs::remove_file(path);
}

#[test]
fn gv_restores_the_previous_selection_and_o_swaps_its_ends() {
    let (mut state, _path) = scratch_state("one\ntwo\nthree\n");
    let selection = |state: &EditorState| state.active_visual_selection();

    apply_keys(&mut state, "gv");
    assert_eq!(state.mode, EditorMode::Normal);
    assert!(
        state
            .status_msg
            .as_deref()
            .is_some_and(|status| status.contains("no previous selection"))
    );

    apply_keys(&mut state, "lvjl\u{1b}gg");
    assert_eq!(state.mode, EditorMode::Normal);
    apply_keys(&mut state, "gv");
    assert_eq!(
        selection(&state),
        Some((
            Selection::new(Pos::new(0, 1), Pos::new(1, 2)),
            VisualModeKind::Char
        ))
    );
    apply_keys(&mut state, "o");
    assert_eq!(state.active_cursor_pos(), Pos::new(0, 1));
    apply_keys(&mut state, "o\u{1b}");

    // The saved selection follows edits made above it.
    apply_keys(&mut state, "ggOzero\u{1b}gv");
    assert_eq!(
        selection(&state),
        Some((
            Selection::new(Pos::new(1, 1), Pos::new(2, 2)),
            VisualModeKind::Char
        ))
    );

    // In visual mode, gv swaps the current and previous selections.
    apply_keys(&mut state, "\u{1b}GkVk");
    let line_selection = selection(&state);
    apply_keys(&mut state, "gv");
    assert_eq!(state.mode, EditorMode::Visual);
    apply_keys(&mut state, "gv");
    assert_eq!(selection(&state), line_selection);

    // A shifted selection can be reselected after leaving visual mode.
    apply_keys(&mut state, "\u{1b}Vj\t\u{1b}gv");
    assert_eq!(state.mode, EditorMode::VisualLine);
    assert_eq!(
        selection(&state).map(|(selection, _)| selection.line_range()),
        Some((2, 3))
    );
}

#[test]
fn gn_selects_and_operates_on_search_matches_with_dot_repeat() {
    let path = temp_file_path("search_match_operator");
    let original = "foo bar foo baz foo\n";
    let search = |state: &mut EditorState, term: &str| {
        state.apply_input(InputAction::EnterSearch, 80, 24);
        for character in term.chars() {
            state.apply_input(InputAction::SearchChar(character), 80, 24);
        }
        state.apply_input(InputAction::SearchEnter, 80, 24);
        apply_keys(state, "0");
    };

    let mut state = state_with_text(path.clone(), original);
    apply_keys(&mut state, "gn");
    assert_eq!(state.mode, EditorMode::Normal);
    assert!(
        state
            .status_msg
            .as_deref()
            .is_some_and(|status| status.contains("pattern not found"))
    );

    search(&mut state, "foo");
    apply_keys(&mut state, "gn");
    assert_eq!(
        state.active_visual_selection(),
        Some((
            Selection::new(Pos::new(0, 0), Pos::new(0, 2)),
            VisualModeKind::Char
        ))
    );
    apply_keys(&mut state, "gn");
    assert_eq!(state.active_cursor_pos(), Pos::new(0, 10));
    apply_keys(&mut state, "\u{1b}$gN");
    assert_eq!(
        state.active_visual_selection(),
        Some((
            Selection::new(Pos::new(0, 18), Pos::new(0, 16)),
            VisualModeKind::Char
        ))
    );

    let mut state = state_with_text(path.clone(), original);
    search(&mut state, "foo");
    apply_keys(&mut state, "cgnqux\u{1b}");
    assert_eq!(
        state.session.active_buffer().to_string(),
        "qux bar foo baz foo\n"
    );
    apply_keys(&mut state, ".");
    assert_eq!(
        state.session.active_buffer().to_string(),
        "qux bar qux baz foo\n"
    );
    apply_keys(&mut state, ".");
    assert_eq!(
        state.session.active_buffer().to_string(),
        "qux bar qux baz qux\n"
    );
    assert_eq!(state.mode, EditorMode::Normal);

    let mut state = state_with_text(path.clone(), original);
    search(&mut state, "foo");
    apply_keys(&mut state, "wdgn");
    assert_eq!(
        state.session.active_buffer().to_string(),
        "foo bar  baz foo\n"
    );
    assert_eq!(state.active_cursor_pos(), Pos::new(0, 8));
    apply_keys(&mut state, "$dgN");
    assert_eq!(state.session.active_buffer().to_string(), "foo bar  baz \n");
    apply_keys(&mut state, "0gUgn");
    assert_eq!(state.session.active_buffer().to_string(), "FOO bar  baz \n");
    let _ = fs::remove_file(path);
}

#[test]
fn number_increments_work_at_the_cursor_and_on_selections() {
    use minui::{Event, KeyKind, KeyModifiers, KeyWithModifiers};

    let path = temp_file_path("number_increments");
    let press = |state: &mut EditorState, c: char, mods: KeyModifiers| {
        let event = Event::KeyWithModifiers(KeyWithModifiers {
            key: KeyKind::Char(c),
            mods,
        });
        let action = crate::input::map_event_with_state(&mut state.input, state.mode, &event);
        state.apply_input(action, 80, 24);
    };
    let alt = KeyModifiers {
        alt: true,
        ..KeyModifiers::none()
    };
    let text = |state: &EditorState| state.session.active_buffer().to_string();

    let mut state = state_with_text(path.clone(), "x = 41;\n");
    press(&mut state, 'a', alt);
    assert_eq!(text(&state), "x = 42;\n");
    assert_eq!(state.active_cursor_pos(), Pos::new(0, 5));
    apply_keys(&mut state, "0");
    apply_keys(&mut state, "3");
    press(&mut state, 'x', alt);
    assert_eq!(text(&state), "x = 39;\n");
    apply_keys(&mut state, ".");
    assert_eq!(text(&state), "x = 36;\n");
    press(&mut state, 'a', KeyModifiers::ctrl());
    assert_eq!(text(&state), "x = 37;\n");
    apply_keys(&mut state, "u");
    assert_eq!(text(&state), "x = 36;\n");
    assert_eq!(
        crate::input::map_event_with_state(
            &mut state.input,
            EditorMode::Normal,
            &Event::KeyWithModifiers(KeyWithModifiers {
                key: KeyKind::Char('x'),
                mods: KeyModifiers::ctrl(),
            }),
        ),
        InputAction::CloseSplit
    );

    let ones = "1\n1\n1\n1\n1\n1\n";
    let mut state = state_with_text(path.clone(), ones);
    apply_keys(&mut state, "V5j");
    press(&mut state, 'a', alt);
    assert_eq!(text(&state), "1\n2\n3\n4\n5\n6\n");
    assert_eq!(state.mode, EditorMode::Normal);
    assert_eq!(state.active_cursor_pos(), Pos::new(0, 0));
    apply_keys(&mut state, "gv");
    press(&mut state, 'a', alt);
    assert_eq!(text(&state), "2\n3\n4\n5\n6\n7\n");
    apply_keys(&mut state, "u");
    assert_eq!(text(&state), "1\n2\n3\n4\n5\n6\n");
    apply_keys(&mut state, "uggV5jg");
    press(&mut state, 'a', alt);
    assert_eq!(text(&state), "2\n3\n4\n5\n6\n7\n");

    let mut state = state_with_text(path.clone(), "let xs = [0, 0, 0];\n");
    apply_keys(&mut state, "f[vf]");
    press(&mut state, 'a', alt);
    assert_eq!(text(&state), "let xs = [0, 1, 2];\n");
    let _ = fs::remove_file(path);
}

#[test]
fn named_marks_jump_in_modal_modes_and_work_as_operator_targets() {
    let original = "first\n  猫abc\nlast\n";
    let (mut state, path) = scratch_state(original);
    let buffer_id = state.session.active_id();
    apply_keys(&mut state, "jllma");
    assert_eq!(
        state.session.active_buffer().mark('a'),
        Some(Pos::new(1, 2))
    );
    assert!(!state.session.active_meta().dirty);
    assert_eq!(undo_history_of(&state, buffer_id).undo_len(), 0);
    apply_keys(&mut state, "lmagg'a");
    assert_eq!(state.active_cursor_pos(), Pos::new(1, 2));
    apply_keys(&mut state, "gg`a");
    assert_eq!(state.active_cursor_pos(), Pos::new(1, 3));
    for mode in [
        EditorMode::Visual,
        EditorMode::VisualLine,
        EditorMode::VisualBlock,
    ] {
        state.mode = EditorMode::Normal;
        apply_keys(&mut state, "gg");
        state.apply_input(InputAction::SetMode(mode), 80, 24);
        let anchor = state.views[&buffer_id].visual_anchor;
        apply_keys(&mut state, "`a");
        assert_eq!(state.mode, mode);
        assert_eq!(state.active_cursor_pos(), Pos::new(1, 3));
        assert_eq!(state.views[&buffer_id].visual_anchor, anchor);
    }
    state.mode = EditorMode::Normal;
    apply_keys(&mut state, "gg0m\u{1b}l");
    assert_eq!(state.active_cursor_pos(), Pos::new(0, 1));
    apply_keys(&mut state, "m1");
    assert!(state.session.active_buffer().mark('b').is_none());
    apply_keys(&mut state, "'b");
    assert_eq!(state.active_cursor_pos(), Pos::new(0, 1));
    assert!(
        state
            .status_msg
            .as_deref()
            .is_some_and(|status| status.contains("not set"))
    );
    apply_keys(&mut state, "gg0fi'agg0;ma");
    assert_eq!(state.active_cursor_pos(), Pos::new(0, 1));
    let other_id = state.session.open_unnamed_buffer();
    assert!(state.session.active_buffer().mark('a').is_none());
    state.session.activate(buffer_id);
    assert_eq!(
        state.session.active_buffer().mark('a'),
        Some(Pos::new(0, 1))
    );
    assert_ne!(buffer_id, other_id);
    for (keys, expected, kind) in [
        ("gg0d'a", "last\n", RegisterKind::Line),
        ("gg0d`a", "abc\nlast\n", RegisterKind::Char),
        ("gg0d'b", original, RegisterKind::Char),
    ] {
        let mut state = state_with_text(path.to_path_buf(), original);
        apply_keys(&mut state, "jlllma");
        apply_keys(&mut state, keys);
        assert_eq!(
            state.session.active_buffer().to_string(),
            expected,
            "{keys}"
        );
        assert_eq!(state.private_register_kind, kind, "{keys}");
    }
    fs::remove_file(path).unwrap();
}

#[test]
fn delmarks_clears_letters_ranges_and_all_marks() {
    let (mut state, _path) = scratch_state("one\ntwo\nthree\n");
    let set_marks = |state: &mut EditorState| {
        for name in ['a', 'b', 'c', 'd', 'x'] {
            state
                .session
                .active_buffer_mut()
                .set_mark(name, Pos::zero());
        }
    };
    let names = |state: &EditorState| {
        state
            .session
            .active_buffer()
            .marks()
            .map(|(name, _)| name)
            .collect::<String>()
    };
    set_marks(&mut state);
    run_command(&mut state, "delmarks a c-d");
    assert_eq!(names(&state), "bx");
    run_command(&mut state, "delm x");
    assert_eq!(names(&state), "b");
    for invalid in ["delmarks", "delmarks d-a", "delmarks A", "delmarks a-"] {
        run_command(&mut state, invalid);
        assert_eq!(names(&state), "b", "{invalid}");
        assert!(
            state
                .status_msg
                .as_deref()
                .is_some_and(|status| status.contains("usage")),
            "{invalid}"
        );
    }
    set_marks(&mut state);
    run_command(&mut state, "delmarks!");
    assert_eq!(names(&state), "");
    assert!(!state.session.active_meta().dirty);
}
