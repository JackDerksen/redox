//! What the model sees of the current file.

use std::hash::{DefaultHasher, Hash, Hasher};

use redox_core::{Pos, TextBuffer};

/// How much of the current file to send.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContextLimits {
    pub prefix_lines: usize,
    pub suffix_lines: usize,
    /// The most lines one suggestion may span.
    pub max_lines: usize,
    /// Longer lines are clipped in the context. A cursor line this long (say,
    /// minified code) gets no suggestion at all.
    pub max_line_chars: usize,
}

impl Default for ContextLimits {
    fn default() -> Self {
        Self {
            prefix_lines: 256,
            suffix_lines: 64,
            max_lines: 1,
            max_line_chars: 1024,
        }
    }
}

/// How far a suggestion may run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineMode {
    /// Finish the cursor line only. Used whenever code follows the cursor.
    Single,
    /// Up to `max_lines` lines, stopping where the block ends.
    Multi { max_lines: usize },
}

impl LineMode {
    pub fn max_lines(self) -> usize {
        match self {
            Self::Single => 1,
            Self::Multi { max_lines } => max_lines.max(1),
        }
    }
}

/// The text around the cursor, split the way fill-in-the-middle wants it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CursorContext {
    /// Whole lines before the cursor line, each ending in `\n`.
    pub input_prefix: String,
    /// The cursor line up to the cursor. The suggestion continues it.
    pub prompt: String,
    /// The cursor line after the cursor.
    pub line_suffix: String,
    /// `line_suffix`, then the lines after the cursor line.
    pub input_suffix: String,
    /// The first few lines after the cursor line, to catch a suggestion that
    /// just repeats them.
    pub next_lines: Vec<String>,
    /// Leading spaces and tabs on the cursor line.
    pub indent: usize,
    pub mode: LineMode,
    /// Two or more spaces typed after code, just before the cursor. They are
    /// left out of `prompt`, so the model chooses the spacing, and a
    /// suggestion may replace them (see [`fit_to_spaces`](crate::fit_to_spaces)).
    pub loose_spaces: String,
}

const ECHO_LINES: usize = 3;

/// Whether `rest`, the code after the cursor on its line, is only closing
/// brackets, as auto-pairing leaves after `(`. A suggestion may type over
/// them, so it may also run to several lines.
pub fn only_closers(rest: &str) -> bool {
    let rest = rest.trim_end();
    !rest.is_empty() && rest.chars().all(|c| matches!(c, ')' | ']' | '}'))
}

/// Builds the context for a suggestion at `cursor`, or `None` when the cursor
/// is somewhere a suggestion would get in the way: right in front of a word or
/// an opening bracket. In front of a closing bracket or punctuation is fine,
/// whatever follows it, as inside `new(|) -> Self {`.
pub fn cursor_context(
    buffer: &TextBuffer,
    cursor: Pos,
    limits: &ContextLimits,
) -> Option<CursorContext> {
    let line_count = buffer.len_lines();
    if cursor.line >= line_count {
        return None;
    }
    let line = buffer.line_string(cursor.line);
    let line = line.trim_end_matches(['\r', '\n']);
    let line_chars = line.chars().count();
    if line_chars > limits.max_line_chars {
        return None;
    }
    let (prompt, line_suffix) = line.split_at(byte_index(line, cursor.col.min(line_chars)));
    if !suffix_allows_suggestion(line_suffix) {
        return None;
    }
    let typed = prompt.trim_end_matches(' ');
    let (prompt, loose_spaces) = if prompt.len() - typed.len() >= 2 && !typed.trim().is_empty() {
        (typed, &prompt[typed.len()..])
    } else {
        (prompt, "")
    };

    let mut input_prefix = String::new();
    for index in cursor.line.saturating_sub(limits.prefix_lines)..cursor.line {
        push_clipped(
            &mut input_prefix,
            &buffer.line_string(index),
            limits.max_line_chars,
        );
        input_prefix.push('\n');
    }

    let mut input_suffix = line_suffix.to_string();
    let mut next_lines = Vec::new();
    let end = cursor
        .line
        .saturating_add(1)
        .saturating_add(limits.suffix_lines)
        .min(line_count);
    for index in cursor.line + 1..end {
        let text = buffer.line_string(index);
        input_suffix.push('\n');
        push_clipped(&mut input_suffix, &text, limits.max_line_chars);
        if next_lines.len() < ECHO_LINES {
            next_lines.push(text.trim_end_matches(['\r', '\n']).to_string());
        }
    }
    input_suffix.push('\n');

    let open_line = line_suffix.trim().is_empty() || only_closers(line_suffix);
    let mode = if limits.max_lines <= 1 || !open_line {
        LineMode::Single
    } else {
        LineMode::Multi {
            max_lines: limits.max_lines,
        }
    };
    Some(CursorContext {
        input_prefix,
        prompt: prompt.to_string(),
        line_suffix: line_suffix.to_string(),
        input_suffix,
        next_lines,
        indent: line.chars().take_while(|c| matches!(c, ' ' | '\t')).count(),
        mode,
        loose_spaces: loose_spaces.to_string(),
    })
}

/// A key for caching the suggestion at this exact spot.
///
/// Covers the text nearest the cursor rather than the whole window, so an
/// edit far away doesn't miss the cache.
pub fn cache_key(path: &str, context: &CursorContext) -> u64 {
    const PREFIX_BYTES: usize = 2048;
    const SUFFIX_BYTES: usize = 512;
    let mut hasher = DefaultHasher::new();
    path.hash(&mut hasher);
    tail(&context.input_prefix, PREFIX_BYTES).hash(&mut hasher);
    context.prompt.hash(&mut hasher);
    context.loose_spaces.hash(&mut hasher);
    head(&context.input_suffix, SUFFIX_BYTES).hash(&mut hasher);
    context.mode.max_lines().hash(&mut hasher);
    hasher.finish()
}

/// Text after the cursor that a suggestion can sit in front of: nothing,
/// or anything that starts with a space, a closing bracket or punctuation.
fn suffix_allows_suggestion(rest: &str) -> bool {
    rest.chars().next().is_none_or(|c| {
        c.is_whitespace()
            || matches!(
                c,
                ')' | ']' | '}' | '>' | ';' | ',' | ':' | '"' | '\'' | '`'
            )
    })
}

fn byte_index(text: &str, char_index: usize) -> usize {
    text.char_indices()
        .nth(char_index)
        .map_or(text.len(), |(index, _)| index)
}

fn push_clipped(out: &mut String, line: &str, max_chars: usize) {
    let line = line.trim_end_matches(['\r', '\n']);
    out.push_str(&line[..byte_index(line, max_chars)]);
}

fn tail(text: &str, max_bytes: usize) -> &str {
    let mut start = text.len().saturating_sub(max_bytes);
    while !text.is_char_boundary(start) {
        start += 1;
    }
    &text[start..]
}

fn head(text: &str, max_bytes: usize) -> &str {
    let mut end = max_bytes.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn buffer(text: &str) -> TextBuffer {
        TextBuffer::from(text)
    }

    fn limits(max_lines: usize) -> ContextLimits {
        ContextLimits {
            max_lines,
            ..ContextLimits::default()
        }
    }

    #[test]
    fn splits_at_the_cursor() {
        let text = buffer("fn main() {\n    let x = \n}\n");
        let context = cursor_context(&text, Pos::new(1, 12), &limits(1)).unwrap();
        assert_eq!(context.input_prefix, "fn main() {\n");
        assert_eq!(context.prompt, "    let x = ");
        assert_eq!(context.line_suffix, "");
        assert_eq!(context.input_suffix, "\n}\n\n");
        assert_eq!(context.next_lines, vec!["}".to_string(), String::new()]);
        assert_eq!(context.indent, 4);
        assert_eq!(context.mode, LineMode::Single);
    }

    #[test]
    fn multi_line_only_at_the_end_of_a_line() {
        let text = buffer("fn main() {\n\n}");
        let context = cursor_context(&text, Pos::new(0, 11), &limits(6)).unwrap();
        assert_eq!(context.mode, LineMode::Multi { max_lines: 6 });

        let text = buffer("call(   \n");
        let context = cursor_context(&text, Pos::new(0, 5), &limits(6)).unwrap();
        assert_eq!(context.mode, LineMode::Multi { max_lines: 6 });

        // Auto-paired brackets may be typed over, so they leave room too.
        let text = buffer("call()\n");
        let context = cursor_context(&text, Pos::new(0, 5), &limits(6)).unwrap();
        assert_eq!(context.line_suffix, ")");
        assert_eq!(context.mode, LineMode::Multi { max_lines: 6 });

        let text = buffer("call();\n");
        let context = cursor_context(&text, Pos::new(0, 5), &limits(6)).unwrap();
        assert_eq!(context.mode, LineMode::Single);
    }

    #[test]
    fn no_suggestion_mid_word_or_before_code() {
        let text = buffer("let value = other;\n");
        assert!(cursor_context(&text, Pos::new(0, 6), &limits(1)).is_none());
        assert!(cursor_context(&text, Pos::new(0, 12), &limits(1)).is_none());
        assert!(cursor_context(&text, Pos::new(0, 17), &limits(1)).is_some());
    }

    #[test]
    fn suggests_in_front_of_closing_brackets_whatever_follows() {
        let text = buffer("    fn new() -> Self {\n    if ok() {\n    run().unwrap();\n");
        let inside_new = cursor_context(&text, Pos::new(0, 11), &limits(8)).unwrap();
        assert_eq!(inside_new.prompt, "    fn new(");
        assert_eq!(inside_new.line_suffix, ") -> Self {");
        assert_eq!(inside_new.mode, LineMode::Single);
        assert!(cursor_context(&text, Pos::new(1, 10), &limits(1)).is_some());
        assert!(cursor_context(&text, Pos::new(2, 8), &limits(1)).is_some());
        // In front of a call's name, or of the call itself.
        assert!(cursor_context(&text, Pos::new(2, 4), &limits(1)).is_none());
        assert!(cursor_context(&text, Pos::new(2, 7), &limits(1)).is_none());
    }

    #[test]
    fn loose_spaces_after_code_are_left_out_of_the_prompt() {
        let text = buffer("let x =   \n    \nlet y = \n");
        let loose = cursor_context(&text, Pos::new(0, 10), &limits(1)).unwrap();
        assert_eq!(loose.prompt, "let x =");
        assert_eq!(loose.loose_spaces, "   ");
        let indent = cursor_context(&text, Pos::new(1, 4), &limits(1)).unwrap();
        assert_eq!(
            (indent.prompt.as_str(), indent.loose_spaces.as_str()),
            ("    ", "")
        );
        let one_space = cursor_context(&text, Pos::new(2, 8), &limits(1)).unwrap();
        assert_eq!(
            (one_space.prompt.as_str(), one_space.loose_spaces.as_str()),
            ("let y = ", "")
        );
        assert_ne!(
            cache_key("a.rs", &loose),
            cache_key(
                "a.rs",
                &CursorContext {
                    loose_spaces: " ".to_string(),
                    ..loose.clone()
                }
            )
        );
    }

    #[test]
    fn windows_are_bounded_and_long_lines_clipped() {
        let lines: Vec<String> = (0..20).map(|i| format!("line {i}")).collect();
        let text = buffer(&lines.join("\n"));
        let small = ContextLimits {
            prefix_lines: 2,
            suffix_lines: 1,
            max_lines: 1,
            max_line_chars: 4,
        };
        let context = cursor_context(&text, Pos::new(10, 0), &small);
        assert!(context.is_none(), "the cursor line itself is too long");

        let small = ContextLimits {
            max_line_chars: 7,
            ..small
        };
        let context = cursor_context(&text, Pos::new(10, 7), &small).unwrap();
        assert_eq!(context.input_prefix, "line 8\nline 9\n");
        assert_eq!(context.input_suffix, "\nline 11\n");

        let long = buffer(&format!("{}\nx", "a".repeat(50)));
        let clipped = ContextLimits {
            max_line_chars: 10,
            ..ContextLimits::default()
        };
        let context = cursor_context(&long, Pos::new(1, 1), &clipped).unwrap();
        assert_eq!(context.input_prefix, format!("{}\n", "a".repeat(10)));
    }

    #[test]
    fn cursor_past_the_end_of_the_line_is_clamped() {
        let text = buffer("abc");
        let context = cursor_context(&text, Pos::new(0, 99), &limits(1)).unwrap();
        assert_eq!(context.prompt, "abc");
        assert!(cursor_context(&text, Pos::new(5, 0), &limits(1)).is_none());
    }

    #[test]
    fn handles_multibyte_text() {
        let text = buffer("let s = \"héllo wörld\";");
        let context = cursor_context(&text, Pos::new(0, 20), &limits(1)).unwrap();
        assert_eq!(context.prompt, "let s = \"héllo wörld");
        assert_eq!(context.line_suffix, "\";");
    }

    #[test]
    fn cache_key_ignores_far_away_text() {
        let near = "x".repeat(4096);
        let a = buffer(&format!("first\n{near}\nlet a = "));
        let b = buffer(&format!("changed\n{near}\nlet a = "));
        let c = buffer(&format!("first\n{near}\nlet b = "));
        let key = |text: &TextBuffer| {
            let limits = ContextLimits {
                max_line_chars: 8192,
                ..limits(1)
            };
            cache_key(
                "a.rs",
                &cursor_context(text, Pos::new(2, 8), &limits).unwrap(),
            )
        };
        assert_eq!(key(&a), key(&b));
        assert_ne!(key(&a), key(&c));
    }

    #[test]
    fn head_and_tail_respect_char_boundaries() {
        assert_eq!(tail("aé", 1), "");
        assert_eq!(tail("aé", 2), "é");
        assert_eq!(head("éa", 1), "");
        assert_eq!(head("éa", 2), "é");
    }
}
