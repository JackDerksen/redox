use tree_sitter::Language;

use crate::ui::style::SyntaxRole;
use crate::ui::syntax::{SyntaxCapture, SyntaxLanguage};

use super::{LanguageConfig, default_refine_role, general_capture_mapping};

pub(super) const ZIG_LANGUAGE: LanguageConfig = LanguageConfig {
    language: SyntaxLanguage::Zig,
    grammar: zig_language,
    // Upstream queries use Neovim's Lua predicates instead of Tree-sitter's regex predicates.
    highlights_queries: &[include_str!("zig.scm")],
    inline_grammar: None,
    inline_highlights_queries: &[],
    extensions: &["zig"],
    scope_kinds: &[],
    capture_mapping: zig_capture_mapping,
    refine_role: default_refine_role,
};

fn zig_language() -> Language {
    tree_sitter_zig::LANGUAGE.into()
}

fn zig_capture_mapping(capture: &str) -> Option<SyntaxCapture> {
    let role = match capture {
        "boolean" => SyntaxRole::Boolean,
        "character" => SyntaxRole::Character,
        "number.float" => SyntaxRole::Float,
        _ => return general_capture_mapping(capture),
    };
    Some(SyntaxCapture { role, priority: 70 })
}
