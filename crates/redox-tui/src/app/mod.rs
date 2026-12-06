//! TUI orchestration between editor state, core mechanisms, and rendering.

pub mod state;

pub use state::{
    AboutPopup, CompletionEntry, CompletionPopup, DiagnosticLine, DiagnosticSeverity, EditorMode,
    EditorState, ExplorerPopup, FinderPopup, FinderPreview, FramePerfSample, FramePerfStats,
    GitDiffSnapshot, GitFileStatusKind, GitGutterKind, LspEntryStatusKind, LspMarketplacePopup,
    PaneRect, PerfPopup, PinSelectorPopup, StatusMessageStyle, TodoItem, TodoPopup, TodoPopupRow,
    TodoPreview,
};
pub(crate) use state::{STATUS_KEY_END, STATUS_KEY_START, status_key};
