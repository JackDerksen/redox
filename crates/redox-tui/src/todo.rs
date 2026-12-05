//! Todo comments: `TODO:`, `FIX:`, `HACK:` and friends.
//!
//! A keyword counts when it is written in capitals at a word boundary and
//! followed by a colon, optionally with an author or ticket in parentheses
//! (`TODO(jack):`). The syntax highlighter only looks for keywords inside
//! comments, so `"TODO:"` in a string or prose in a Markdown file is left alone.

use std::ops::Range;

/// The kinds of todo comment, each with its own colour.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum TodoKind {
    Fix,
    Todo,
    Hack,
    Warn,
    Perf,
    Note,
    Test,
}

impl TodoKind {
    pub const ALL: [Self; 7] = [
        Self::Fix,
        Self::Todo,
        Self::Hack,
        Self::Warn,
        Self::Perf,
        Self::Note,
        Self::Test,
    ];

    /// The name shown in the todo list.
    pub fn label(self) -> &'static str {
        match self {
            Self::Fix => "FIX",
            Self::Todo => "TODO",
            Self::Hack => "HACK",
            Self::Warn => "WARN",
            Self::Perf => "PERF",
            Self::Note => "NOTE",
            Self::Test => "TEST",
        }
    }

    /// Every keyword that marks a comment of this kind.
    pub fn keywords(self) -> &'static [&'static str] {
        match self {
            Self::Fix => &["FIX", "FIXME", "BUG", "FIXIT", "ISSUE"],
            Self::Todo => &["TODO"],
            Self::Hack => &["HACK"],
            Self::Warn => &["WARN", "WARNING", "XXX"],
            Self::Perf => &["PERF", "PERFORMANCE", "OPTIM", "OPTIMIZE"],
            Self::Note => &["NOTE", "INFO"],
            Self::Test => &["TEST", "TESTING", "PASSED", "FAILED"],
        }
    }

    pub fn from_keyword(word: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|kind| kind.keywords().contains(&word))
    }
}

/// A keyword found in a line of comment text. Ranges are byte offsets into the searched text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TodoMatch {
    pub kind: TodoKind,
    /// The keyword through its colon, including any `(author)`.
    pub keyword: Range<usize>,
    /// What follows the colon, trimmed, up to the end of the comment on this line.
    pub message: Range<usize>,
}

/// The first todo keyword in `text`, a single line of comment.
pub fn find_todo(text: &str) -> Option<TodoMatch> {
    let bytes = text.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        if !bytes[index].is_ascii_uppercase() || (index > 0 && is_word_byte(bytes[index - 1])) {
            index += 1;
            continue;
        }
        let word_end = index
            + bytes[index..]
                .iter()
                .take_while(|byte| byte.is_ascii_uppercase())
                .count();
        if let Some(kind) = TodoKind::from_keyword(&text[index..word_end])
            && let Some(colon) = colon_after_keyword(bytes, word_end)
        {
            let keyword = index..colon + 1;
            return Some(TodoMatch {
                kind,
                message: message_range(text, keyword.end),
                keyword,
            });
        }
        index = word_end.max(index + 1);
    }
    None
}

/// The colon closing a keyword that ends at `next`: directly after it, or after `(author)`.
fn colon_after_keyword(bytes: &[u8], next: usize) -> Option<usize> {
    match bytes.get(next)? {
        b':' => Some(next),
        b'(' => {
            let close = next + bytes[next..].iter().position(|byte| *byte == b')')?;
            (bytes.get(close + 1) == Some(&b':')).then_some(close + 1)
        }
        _ => None,
    }
}

fn message_range(text: &str, start: usize) -> Range<usize> {
    let rest = &text[start..];
    let mut message = rest.trim_end();
    for closer in ["*/", "-->", "]]"] {
        message = message.strip_suffix(closer).unwrap_or(message).trim_end();
    }
    let leading = message.len() - message.trim_start().len();
    start + leading..start + message.len()
}

fn is_word_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(text: &str) -> Option<(TodoKind, &str, &str)> {
        find_todo(text).map(|todo| (todo.kind, &text[todo.keyword], &text[todo.message]))
    }

    #[test]
    fn keywords_need_capitals_a_word_boundary_and_a_colon() {
        assert_eq!(
            found("// TODO: add tests"),
            Some((TodoKind::Todo, "TODO:", "add tests"))
        );
        assert_eq!(
            found("# FIXME(jack): leaks"),
            Some((TodoKind::Fix, "FIXME(jack):", "leaks"))
        );
        assert_eq!(found("-- XXX:"), Some((TodoKind::Warn, "XXX:", "")));
        assert_eq!(found("// todo: lowercase"), None);
        assert_eq!(found("// TODO without a colon"), None);
        assert_eq!(found("// MYTODO: inside a word"), None);
        assert_eq!(found("// TODOS: plural"), None);
        assert_eq!(found("// TODO (spaced): no"), None);
    }

    #[test]
    fn the_first_keyword_wins_and_closers_are_trimmed() {
        assert_eq!(
            found("/* NOTE: see HACK: below */"),
            Some((TodoKind::Note, "NOTE:", "see HACK: below"))
        );
        assert_eq!(
            found("<!-- PERF: slow -->"),
            Some((TodoKind::Perf, "PERF:", "slow"))
        );
        assert_eq!(
            found("// A WARNING: shouting"),
            Some((TodoKind::Warn, "WARNING:", "shouting"))
        );
    }
}
