use tree_sitter::Language;

use crate::ui::style::SyntaxRole;
use crate::ui::syntax::{SyntaxCapture, SyntaxLanguage};

use super::{LanguageConfig, default_refine_role, general_capture_mapping};

pub(super) const SWIFT_LANGUAGE: LanguageConfig = LanguageConfig {
    language: SyntaxLanguage::Swift,
    grammar: swift_language,
    highlights_queries: &[tree_sitter_swift::HIGHLIGHTS_QUERY],
    inline_grammar: None,
    inline_highlights_queries: &[],
    extensions: &["swift"],
    scope_kinds: &[],
    capture_mapping: swift_capture_mapping,
    refine_role: default_refine_role,
};

fn swift_language() -> Language {
    tree_sitter_swift::LANGUAGE.into()
}

fn swift_capture_mapping(capture: &str) -> Option<SyntaxCapture> {
    let role = match capture {
        "boolean" => SyntaxRole::Boolean,
        "number.float" => SyntaxRole::Float,
        "function.call" => SyntaxRole::Function,
        "character.special" => SyntaxRole::PunctuationSpecial,
        "string.regexp" => SyntaxRole::String,
        _ if capture.starts_with("keyword.") => {
            return general_capture_mapping(capture).or_else(|| general_capture_mapping("keyword"));
        }
        _ => return general_capture_mapping(capture),
    };
    Some(SyntaxCapture { role, priority: 70 })
}
