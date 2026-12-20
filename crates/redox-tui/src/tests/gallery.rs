//! A visual gallery of the editor's popups and widgets, for design review.
//!
//! Ignored by default. Run it with an output path to write an HTML page that
//! renders every scene with its real colours:
//!
//! ```sh
//! REDOX_GALLERY=/tmp/gallery.html cargo test -p redox-tui gallery -- --ignored
//! ```

use std::fmt::Write as _;
use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

use crossterm::style::Attribute;
use minui::prelude::input::{Event, KeyKind};
use minui::{Color, KeyModifiers, KeyWithModifiers};
use redox_core::EditorSession;

use super::TestWindow;
use super::support::{keys, lock};
use crate::app::state::{
    CodeActionPopup, CodeActionPopupEntry, CompletionEntry, CompletionPopup, DiagnosticSeverity,
    DiagnosticsCodeActionsPane, DiagnosticsPopup, DiagnosticsPopupEntry, DiagnosticsPopupFocus,
    SymbolInfoBlock, SymbolInfoKind, SymbolInfoPopup,
};
use crate::app::{EditorState, FramePerfSample, StatusMessageStyle, status_key};
use crate::event_loop::handle_editor_event;
use crate::project::Project;
use crate::ui::style::dim_foreground_color;
use crate::ui::widgets::popup::MouseRect;
use crate::ui::{
    UiStyle, build_symbol_info_source_lines, draw_code_actions_popup, draw_completion_popup,
    draw_diagnostics_popup, draw_symbol_info_popup, wrap_symbol_info_lines,
};
use crate::view::draw_buffer_view;

const MAIN_RS: &str = r#"use std::collections::HashMap;

/// Tracks open buffers by their id.
pub struct Registry {
    buffers: HashMap<u32, Buffer>,
    next_id: u32,
}

impl Registry {
    pub fn new() -> Self {
        // TODO: preallocate from the session file
        Self { buffers: HashMap::new(), next_id: 1 }
    }

    pub fn insert(&mut self, buffer: Buffer) -> u32 {
        let id = self.next_id;
        self.next_id += 1;
        // FIX: ids wrap after u32::MAX inserts
        self.buffers.insert(id, buffer);
        id
    }

    pub fn get(&self, id: u32) -> Option<&Buffer> {
        self.buffers.get(&id) // NOTE: cheap, no clone
    }
}

fn main() {
    let mut registry = Registry::new();
    let id = registry.insert(Buffer::default());
    println!("opened {id}");
}
"#;

fn project() -> tempfile::TempDir {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    for dir in ["src/app", "src/ui/widgets", "docs"] {
        fs::create_dir_all(root.join(dir)).unwrap();
    }
    fs::write(root.join("src/main.rs"), MAIN_RS).unwrap();
    fs::write(
        root.join("src/app/mod.rs"),
        "pub mod state;\n// HACK: re-export until the split lands\npub use state::*;\n",
    )
    .unwrap();
    fs::write(root.join("src/app/state.rs"), "pub struct State;\n").unwrap();
    fs::write(
        root.join("src/ui/widgets/popup.rs"),
        "// PERF: cache the frame between draws\npub fn draw() {}\n",
    )
    .unwrap();
    fs::write(root.join("src/ui/mod.rs"), "pub mod widgets;\n").unwrap();
    fs::write(
        root.join("README.md"),
        "# Project\n\nA small example.\n\n<!-- TODO: screenshots -->\n",
    )
    .unwrap();
    fs::write(root.join("docs/guide.md"), "# Guide\n").unwrap();
    fs::write(root.join("Cargo.toml"), "[package]\nname = \"demo\"\n").unwrap();
    fs::write(root.join(".gitignore"), "target/\n").unwrap();
    directory
}

fn editor(root: &Path) -> EditorState {
    let mut state =
        EditorState::new(EditorSession::open_initial_file(root.join("src/main.rs")).unwrap());
    state.attach_project(Project::in_tree(root.to_path_buf()));
    keys(&mut state, "12G");
    state
}

fn ctrl_shift(state: &mut EditorState, c: char) {
    handle_editor_event(
        state,
        &mut None,
        Event::KeyWithModifiers(KeyWithModifiers {
            key: KeyKind::Char(c),
            mods: KeyModifiers {
                ctrl: true,
                shift: true,
                ..KeyModifiers::default()
            },
        }),
    );
}

fn render(state: &mut EditorState, style: &UiStyle, width: u16, height: u16) -> TestWindow {
    let mut window = TestWindow::new(width, height);
    draw_buffer_view(state, style, &mut window, &mut FramePerfSample::default()).unwrap();
    window
}

fn wait(mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !done() {
        assert!(Instant::now() < deadline, "timed out");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Fades every foreground towards the background, as behind modal popups.
fn dim(window: &mut TestWindow, style: &UiStyle) {
    for row in &mut window.styles {
        for cell in row {
            if let Some(colors) = cell.colors.as_mut() {
                colors.fg = dim_foreground_color(colors.fg, style.theme.bg, style.dim_amount);
            }
        }
    }
}

struct Scene {
    name: String,
    window: TestWindow,
    /// The cells to show: the popups' frames with a margin, or everything.
    crop: (usize, usize, usize, usize),
}

const CROP_MARGIN: u16 = 3;

/// The popups the last draw left mouse targets for.
fn frames(state: &EditorState) -> Vec<MouseRect> {
    state
        .mouse
        .popups
        .iter()
        .flat_map(|popup| popup.frames.iter().copied())
        .collect()
}

fn crop(window: &TestWindow, frames: &[MouseRect]) -> (usize, usize, usize, usize) {
    if frames.is_empty() {
        return (0, 0, window.width as usize, window.height as usize);
    }
    let left = frames
        .iter()
        .map(|f| f.x)
        .min()
        .unwrap()
        .saturating_sub(CROP_MARGIN);
    let top = frames
        .iter()
        .map(|f| f.y)
        .min()
        .unwrap()
        .saturating_sub(CROP_MARGIN);
    let right = frames
        .iter()
        .map(|f| f.x + f.width)
        .max()
        .unwrap()
        .saturating_add(CROP_MARGIN)
        .min(window.width);
    let bottom = frames
        .iter()
        .map(|f| f.y + f.height)
        .max()
        .unwrap()
        .saturating_add(CROP_MARGIN)
        .min(window.height);
    (left as usize, top as usize, right as usize, bottom as usize)
}

#[test]
#[ignore = "writes a design review page; run with REDOX_GALLERY=<path>"]
fn gallery() {
    let Ok(output) = std::env::var("REDOX_GALLERY") else {
        return;
    };
    // The scenes run inside a temporary project, so a relative path must be
    // resolved first.
    let output = std::path::absolute(output).unwrap();
    let _lock = lock();
    let directory = project();
    let root = fs::canonicalize(directory.path()).unwrap();
    let style = UiStyle::default();
    let icons = UiStyle {
        icons_enabled: true,
        ..UiStyle::default()
    };
    let working_directory = WorkingDirectory::enter(&root);
    let mut scenes = Vec::new();
    let mut scene = |name: &str, window: TestWindow, frames: Vec<MouseRect>| {
        let crop = crop(&window, &frames);
        scenes.push(Scene {
            name: name.to_string(),
            window,
            crop,
        })
    };

    // Editor chrome.
    let mut state = editor(&root);
    let window = render(&mut state, &style, 120, 30);
    scene("Editor", window, frames(&state));
    state.set_status("Wrote src/main.rs, 38 lines");
    let window = render(&mut state, &style, 120, 30);
    scene("Toast", window, frames(&state));

    // Toasts: long, errors with paths, confirmations, macros, beside tabs.
    for (name, message, error) in [
        (
            "Toast, long",
            format!(
                "explorer has unsaved changes; use {} to save or {} to discard",
                status_key(":w"),
                status_key("Esc")
            ),
            false,
        ),
        (
            "Toast, error",
            "could not open /Users/jack/dev/redox/crates/redox-tui/src/app/state.rs: Permission denied (os error 13)".into(),
            true,
        ),
        (
            "Toast, partial failure",
            "format failed: rustfmt exited with status 1 (written anyway)".into(),
            true,
        ),
        (
            "Toast, aside",
            format!(
                "sidebar has unsaved changes ({} applies them, {} undoes them)",
                status_key(":w"),
                status_key("u")
            ),
            false,
        ),
        ("Toast, short", "yanked".into(), false),
    ] {
        let mut state = editor(&root);
        if error {
            state.set_status_error(message);
        } else {
            state.set_status(message);
        }
        let window = render(&mut state, &style, 100, 14);
        scene(name, window, Vec::new());
    }
    let mut state = editor(&root);
    state.set_status_sticky_lines(vec![
        (
            "confirm deletion of 3 entries:".into(),
            StatusMessageStyle::Normal,
        ),
        (" src/app/".into(), StatusMessageStyle::Normal),
        (" src/ui/mod.rs".into(), StatusMessageStyle::Normal),
        (" Cargo.toml".into(), StatusMessageStyle::Normal),
        (
            format!("press {}", status_key("y")),
            StatusMessageStyle::Dim,
        ),
    ]);
    let window = render(&mut state, &style, 100, 14);
    scene("Toast, confirmation", window, Vec::new());
    let mut state = editor(&root);
    keys(&mut state, "Qq");
    state.set_status("yanked");
    let window = render(&mut state, &style, 100, 14);
    scene("Toast, recording", window, Vec::new());
    let mut state = editor(&root);
    state.tabline = crate::config::TablineConfig {
        enabled: true,
        hide_single_buffer: false,
    };
    state.set_status("reloaded from disk");
    let window = render(&mut state, &style, 100, 14);
    scene("Toast, with tabs", window, Vec::new());

    // Zen: the sidebar shows over the code only while it has focus.
    let mut state = editor(&root);
    state.configure_explorer(crate::config::ExplorerConfig {
        style: crate::config::ExplorerLayout::Sidebar,
        ..crate::config::ExplorerConfig::default()
    });
    state.set_sidebar_root_for_test(root.clone());
    state.toggle_zen();
    state.clear_status();
    keys(&mut state, " e");
    let window = render(&mut state, &style, 120, 30);
    scene("Zen, sidebar focused", window, Vec::new());
    keys(&mut state, "\x1b");
    let window = render(&mut state, &style, 120, 30);
    scene("Zen, editor focused", window, Vec::new());

    // Finder, wide with a preview and narrow without.
    for (width, height) in [(160, 40), (100, 30)] {
        let mut state = editor(&root);
        keys(&mut state, "  ");
        wait(|| {
            state.poll_finder_results();
            state.finder_popup().is_some_and(|popup| !popup.indexing)
        });
        keys(&mut state, "rs");
        wait(|| {
            state.poll_finder_results();
            state
                .finder_popup()
                .is_some_and(|popup| !popup.indexing && popup.preview.is_some())
        });
        let window = render(&mut state, &style, width, height);
        scene(&format!("Finder {width}×{height}"), window, frames(&state));
    }

    // Todos.
    let mut state = editor(&root);
    keys(&mut state, " t");
    wait(|| {
        state.poll_todo_scan();
        state.todo_popup().is_some_and(|popup| !popup.scanning)
    });
    let window = render(&mut state, &style, 160, 40);
    scene("Todos", window, frames(&state));

    // Pinboard.
    let mut state = editor(&root);
    ctrl_shift(&mut state, 'P');
    let window = render(&mut state, &style, 120, 30);
    scene("Pinboard", window, frames(&state));

    // Command line and search.
    let mut state = editor(&root);
    keys(&mut state, ":e src/ma");
    let window = render(&mut state, &style, 120, 30);
    scene("Command line", window, frames(&state));
    let mut state = editor(&root);
    keys(&mut state, "/buffer");
    state.poll_search_preview(Instant::now() + Duration::from_secs(1));
    let window = render(&mut state, &style, 120, 30);
    scene("Search", window, frames(&state));
    let mut state = editor(&root);
    keys(&mut state, ":%s/buffer/item");
    let window = render(&mut state, &style, 120, 30);
    scene("Substitute", window, frames(&state));

    // About, explorer, language tools.
    let mut state = editor(&root);
    keys(&mut state, ":about\n");
    let window = render(&mut state, &style, 120, 32);
    scene("About", window, frames(&state));
    let mut state = editor(&root);
    keys(&mut state, ":explorer\n");
    let window = render(&mut state, &style, 120, 30);
    scene("Explorer", window, frames(&state));
    let mut state = editor(&root);
    keys(&mut state, ":explorer\n");
    let window = render(&mut state, &icons, 120, 30);
    scene("Explorer (icons)", window, frames(&state));
    let mut state = editor(&root);
    keys(&mut state, ":lsp list\n");
    let window = render(&mut state, &style, 120, 30);
    scene("Language tools", window, frames(&state));

    // Performance.
    let mut state = editor(&root);
    keys(&mut state, ":perf\n");
    state.record_perf_sample(FramePerfSample {
        frame: Duration::from_micros(6_400),
        flush: Duration::from_micros(1_300),
        load: Duration::from_micros(200),
        snapshot: Duration::from_micros(400),
        syntax: Duration::from_micros(2_400),
        overlays: Duration::from_micros(300),
        lines: Duration::from_micros(900),
        status: Duration::from_micros(100),
        input: Duration::from_micros(50),
        event_count: 3,
    });
    let window = render(&mut state, &style, 120, 30);
    scene("Performance", window, frames(&state));

    // Which-key.
    let mut state = editor(&root);
    keys(&mut state, " ");
    let popup = state.which_key_popup(Instant::now() + Duration::from_secs(60));
    let mut window = render(&mut state, &style, 120, 30);
    let mut drawn = Vec::new();
    if let Some(popup) = popup
        && let Some((_, mouse)) =
            crate::ui::draw_which_key_popup(&popup, &style, &mut window).unwrap()
    {
        drawn = mouse.frames;
    }
    scene("Which-key", window, drawn);

    // Language server popups, drawn over the editor.
    let mut state = editor(&root);
    let mut window = render(&mut state, &style, 120, 30);
    let rows = crate::ui::widgets::completion::CompletionRows::new(
        120,
        29,
        12,
        completion().entries.len(),
        None,
    );
    let mouse = draw_completion_popup(&completion(), &style, &mut window, 17, 0, rows).unwrap();
    scene("Completion", window, mouse.unwrap().frames);
    let mut window = render(&mut state, &icons, 120, 30);
    let mouse = draw_completion_popup(&completion(), &icons, &mut window, 17, 0, rows).unwrap();
    scene("Completion (icons)", window, mouse.unwrap().frames);

    let blocks = [
        SymbolInfoBlock {
            kind: SymbolInfoKind::Code {
                language: Some("rust".into()),
            },
            text: "pub fn insert(&mut self, buffer: Buffer) -> u32".into(),
        },
        SymbolInfoBlock {
            kind: SymbolInfoKind::Markdown,
            text: "Adds `buffer` to the registry and returns its new id.\n\nIds are never reused while the registry lives.".into(),
        },
    ];
    let lines = wrap_symbol_info_lines(&build_symbol_info_source_lines(&blocks), 60);
    let mut window = render(&mut state, &style, 120, 30);
    let mouse = draw_symbol_info_popup(
        &SymbolInfoPopup {
            title: "insert",
            display_lines: &lines,
            scroll: 0,
        },
        &style,
        &mut window,
        14,
        12,
    )
    .unwrap();
    scene("Hover", window, mouse.unwrap().frames);

    let mut window = render(&mut state, &style, 120, 30);
    dim(&mut window, &style);
    let mouse = draw_diagnostics_popup(&diagnostics(None), &style, &mut window).unwrap();
    scene("Diagnostics", window, mouse.frames);
    let mut window = render(&mut state, &style, 120, 30);
    dim(&mut window, &style);
    let mouse = draw_diagnostics_popup(
        &diagnostics(Some(DiagnosticsCodeActionsPane {
            title: "Quick fixes for E0599".into(),
            entries: actions(),
            selected: 0,
            scroll: 0,
            loading: false,
        })),
        &style,
        &mut window,
    )
    .unwrap();
    scene("Diagnostics with quick fixes", window, mouse.frames);
    let mut window = render(&mut state, &style, 120, 30);
    dim(&mut window, &style);
    let mouse = draw_code_actions_popup(
        &CodeActionPopup {
            title: "Code actions at 18:9".into(),
            entries: actions(),
            selected: 1,
            scroll: 0,
        },
        &style,
        &mut window,
    )
    .unwrap();
    scene("Code actions", window, mouse.frames);

    drop(working_directory);

    fs::write(&output, page(&scenes, &style, 13)).unwrap();
    // Each scene also gets a page of its own, beside the combined one.
    let mut directory = output.with_extension("");
    if directory == output {
        directory.as_mut_os_string().push(".scenes");
    }
    fs::create_dir_all(&directory).unwrap();
    for (index, scene) in scenes.iter().enumerate() {
        fs::write(
            directory.join(format!("{index:02}.html")),
            page(std::slice::from_ref(scene), &style, 15),
        )
        .unwrap();
    }
}

/// Works inside a directory, and returns to the previous one when dropped,
/// even if a scene panics.
struct WorkingDirectory {
    previous: std::path::PathBuf,
}

impl WorkingDirectory {
    fn enter(directory: &Path) -> Self {
        let previous = std::env::current_dir().unwrap();
        std::env::set_current_dir(directory).unwrap();
        Self { previous }
    }
}

impl Drop for WorkingDirectory {
    fn drop(&mut self) {
        let _ = std::env::set_current_dir(&self.previous);
    }
}

fn completion() -> CompletionPopup {
    let entry = |kind: &str, keyword: &str, matched: usize| CompletionEntry {
        kind: Some(kind.into()),
        keyword: keyword.into(),
        highlights: std::iter::once(0..matched).collect(),
    };
    CompletionPopup {
        entries: vec![
            entry("method", "insert", 3),
            entry("method", "insert_with", 3),
            entry("field", "inserted_count", 3),
            entry("function", "ins_sort", 3),
            entry("keyword", "in", 2),
            entry("struct", "InsertGuard", 3),
        ],
        selected: 1,
        scroll: 0,
    }
}

fn actions() -> Vec<CodeActionPopupEntry> {
    let action = |title: &str, kind: &str, preferred| CodeActionPopupEntry {
        title: title.into(),
        kind: Some(kind.into()),
        preferred,
    };
    vec![
        action("Import `std::collections::HashMap`", "quickfix", true),
        action("Replace `u32` with `usize`", "quickfix", false),
        action("Extract into function", "refactor.extract", false),
        action("Inline variable", "refactor.inline", false),
    ]
}

fn diagnostics(code_actions: Option<DiagnosticsCodeActionsPane>) -> DiagnosticsPopup {
    let entry = |severity, line, col, summary: &str| DiagnosticsPopupEntry {
        severity,
        line,
        col,
        end_col: col + 4,
        summary: summary.into(),
        message: format!(
            "{summary}\n\nthe method was found for `HashMap<u32, Buffer>`, but its trait bounds were not satisfied"
        ),
    };
    let focus = if code_actions.is_some() {
        DiagnosticsPopupFocus::CodeActions
    } else {
        DiagnosticsPopupFocus::Diagnostics
    };
    DiagnosticsPopup {
        entries: vec![
            entry(
                DiagnosticSeverity::Error,
                3,
                13,
                "cannot find type `Buffer` in this scope",
            ),
            entry(
                DiagnosticSeverity::Error,
                17,
                8,
                "no method named `insert` found for struct `HashMap`",
            ),
            entry(
                DiagnosticSeverity::Warning,
                13,
                4,
                "unused variable: `capacity`",
            ),
            entry(
                DiagnosticSeverity::Information,
                27,
                0,
                "function `main` is never used outside tests",
            ),
            entry(
                DiagnosticSeverity::Hint,
                24,
                25,
                "consider borrowing here: `&id`",
            ),
        ],
        selected: 1,
        scroll: 0,
        detail_scroll: 0,
        focus,
        code_actions,
    }
}

fn css(color: Color, fallback: Color) -> String {
    match color {
        Color::Rgb { r, g, b } => format!("#{r:02x}{g:02x}{b:02x}"),
        Color::Transparent | Color::Reset => css(fallback, Color::Rgb { r: 0, g: 0, b: 0 }),
        other => format!("{other:?}").to_lowercase(),
    }
}

fn page(scenes: &[Scene], style: &UiStyle, font_px: u16) -> String {
    let line_px = font_px + font_px / 4 + 1;
    let bg = style.theme.bg;
    let fg = style.theme.white;
    let mut html = String::new();
    let _ = write!(
        html,
        "<!DOCTYPE html><html><head><meta charset=\"utf-8\"><title>Redox popup gallery</title><style>\
         body{{background:#0e0d10;color:#bbb;font:13px -apple-system,sans-serif;margin:24px}}\
         h2{{font-weight:500;font-size:13px;margin:28px 0 8px;color:#999}}\
         .term{{display:inline-block;background:{};padding:0;border-radius:6px;overflow:hidden;box-shadow:0 0 0 1px #2a2930}}\
         .row{{height:{line_px}px;white-space:pre;font:{font_px}px/{line_px}px 'JetBrainsMono Nerd Font','SF Mono',Menlo,monospace}}\
         .row span{{display:inline-block;height:{line_px}px}}\
         </style></head><body>",
        css(bg, bg)
    );
    for scene in scenes {
        let _ = write!(html, "<h2>{}</h2><div class=\"term\">", scene.name);
        let window = &scene.window;
        let (left, top, right, bottom) = scene.crop;
        for y in top..bottom {
            html.push_str("<div class=\"row\">");
            let mut x = left;
            while x < right {
                let style = window.styles[y][x];
                let mut text = String::new();
                while x < right && window.styles[y][x] == style {
                    let ch = window.cells[y][x];
                    match ch {
                        '<' => text.push_str("&lt;"),
                        '>' => text.push_str("&gt;"),
                        '&' => text.push_str("&amp;"),
                        ch => text.push(ch),
                    }
                    x += 1;
                }
                let colors = style.colors.unwrap_or_default();
                let content = style.to_crossterm();
                let attrs = content.attributes;
                let (mut text_color, mut fill) = (css(colors.fg, fg), css(colors.bg, bg));
                if attrs.has(Attribute::Reverse) {
                    std::mem::swap(&mut text_color, &mut fill);
                }
                let mut decoration = String::new();
                if attrs.has(Attribute::Bold) {
                    decoration.push_str("font-weight:700;");
                }
                if attrs.has(Attribute::Italic) {
                    decoration.push_str("font-style:italic;");
                }
                if attrs.has(Attribute::Underlined) {
                    decoration.push_str("text-decoration:underline;");
                }
                if attrs.has(Attribute::Undercurled) {
                    decoration.push_str("text-decoration:underline wavy;");
                }
                if attrs.has(Attribute::Dim) {
                    decoration.push_str("opacity:.6;");
                }
                let _ = write!(
                    html,
                    "<span style=\"color:{text_color};background:{fill};{decoration}\">{text}</span>"
                );
            }
            html.push_str("</div>");
        }
        html.push_str("</div>");
    }
    html.push_str("</body></html>");
    html
}
