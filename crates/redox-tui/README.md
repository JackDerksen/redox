# redox-tui

Terminal UI frontend for Redox, built on MinUI.

`redox-tui` owns the interactive terminal application. It uses `redox-core` for editing and sessions, `redox-lsp` for language tools, and `redox-assist` for experimental inline suggestions and fixes. Suggestions are off by default.

Most users should install the top-level `redox-editor` package, which exposes the `redox` binary. This crate is published separately because it is the frontend runtime used by that package.

## What lives here

- The MinUI event loop and terminal window integration
- Input mapping for normal, insert, command, search, finder, pinboard, and visual modes
- Per-buffer cursor and viewport state
- LSP request timing, cancellation, completion UX, and diagnostic presentation
- Command handling, undo/redo state, search state, and editor actions
- Editable file explorer (popup or sidebar), fuzzy finder, and project todo list
- Tab bar, docked undo tree, and per-project pinboard and session state
- Integrated terminal and local model controls
- Status bar, status toast, command line, about popup, and performance popup widgets
- Tree-sitter syntax highlighting, smart indenting, overlays, delimiter highlights, and scope guides

## Layout

```text
src/
├── app/
│   ├── state.rs    # Main EditorState and mode model
│   └── state/      # Commands, editing, explorer, finder, perf, search, surfaces, tests
├── input/          # Event mapping, counts/operators, cursor projection
├── ui/
│   ├── syntax/     # Tree-sitter language adapters
│   ├── widgets/    # Popup/status/rendered UI components
│   ├── overlays.rs # Scope guides, delimiter highlights, colour column
│   ├── render.rs   # Text snapshot and render helpers
│   └── style.rs    # Theme roles, colours, formatting, and layout defaults
├── event_loop.rs   # Input and redraw loop
├── terminal.rs     # Integrated terminal
└── lib.rs          # Runtime entry point
```

## Development

Run this crate's tests from the workspace root:

```bash
cargo test -p redox-tui
```

Run the whole editor locally through the top-level package:

```bash
cargo run -p redox-editor -- ./README.md
```

## Related crates

- [redox-core](https://crates.io/crates/redox-core)
- [redox-lsp](https://crates.io/crates/redox-lsp)
- [redox-assist](https://crates.io/crates/redox-assist)
- [redox-editor](https://crates.io/crates/redox-editor)
