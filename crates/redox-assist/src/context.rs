//! What the model sees of the current file.

use std::hash::{DefaultHasher, Hash, Hasher};

use redox_core::{Pos, TextBuffer, TextSlice};

/// How much of the current file to send.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContextLimits {
    pub prefix_lines: usize,
    pub suffix_lines: usize,
    /// How many lines a suggestion runs to before it stops at the next line
    /// that leaves no bracket open (see [`LineMode::Multi`]).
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

/// How many times its usual length a suggestion may run to finish a block
/// it opened: in lines, and in the tokens and time it may take.
pub const BLOCK_ALLOWANCE: u32 = 4;

/// How far a suggestion may run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineMode {
    /// Finish the cursor line only. Used whenever code follows the cursor.
    Single,
    /// Several lines, stopping where the cursor's block ends. A block the
    /// cursor line opens is written to its end; otherwise the suggestion
    /// runs to `max_lines`, then on to the first line that leaves no bracket
    /// open. Either way it stops at [`LineMode::block_lines`].
    Multi { max_lines: usize },
}

impl LineMode {
    pub fn max_lines(self) -> usize {
        match self {
            Self::Single => 1,
            Self::Multi { max_lines } => max_lines.max(1),
        }
    }

    /// The most lines a suggestion may span while finishing a block.
    pub fn block_lines(self) -> usize {
        match self {
            Self::Single => 1,
            Self::Multi { .. } => self.max_lines().saturating_mul(BLOCK_ALLOWANCE as usize),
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
    /// `line_suffix`, then the lines after the cursor line. A `line_suffix`
    /// of only closing brackets is left out (see [`only_closers`]).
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
/// them, so it may also run to several lines, and the model writes its own
/// instead of seeing them.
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
    let line = full_line(buffer, cursor.line, limits.max_line_chars)?;
    let line_chars = line.chars().count();
    let (prompt, line_suffix) = line.split_at(byte_index(&line, cursor.col.min(line_chars)));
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
        input_prefix.extend(clipped_line(buffer, index, limits.max_line_chars).chunks());
        input_prefix.push('\n');
    }

    // A suggestion types over closing brackets that are all the cursor line
    // has left, as auto-pairing leaves them, so the model writes its own.
    // Shown them, it ends its answer wherever they would close something:
    // after `func (` it writes a whole function, then stops at `return
    // out.String(` and leaves the `)` to close that call and the `}` out.
    let mut input_suffix = if only_closers(line_suffix) {
        String::new()
    } else {
        line_suffix.to_string()
    };
    let mut next_lines = Vec::new();
    let end = cursor
        .line
        .saturating_add(1)
        .saturating_add(limits.suffix_lines)
        .min(line_count);
    for index in cursor.line + 1..end {
        let text = clipped_line(buffer, index, limits.max_line_chars);
        input_suffix.push('\n');
        input_suffix.extend(text.chunks());
        if next_lines.len() < ECHO_LINES {
            next_lines.push(text.to_string());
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
    // input_suffix omits auto-paired closers, but cleanup and placement
    // both depend on exactly which ones are in the buffer.
    context.line_suffix.hash(&mut hasher);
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

/// Read only the requested prefix, even for a very long minified line.
pub(crate) fn clipped_line(buffer: &TextBuffer, index: usize, limit: usize) -> TextSlice<'_> {
    let range = buffer.line_char_range(index);
    let mut end = range.end.min(range.start.saturating_add(limit));
    if end == range.end && end > range.start && buffer.char(end - 1) == Some('\r') {
        end -= 1;
    }
    buffer.slice_chars_ref(range.start, end)
}

/// An edit target must fit in full. Never replace a line from a clipped copy.
pub(crate) fn full_line(buffer: &TextBuffer, index: usize, limit: usize) -> Option<String> {
    let line = clipped_line(buffer, index, limit.saturating_add(1));
    (line.len_chars() <= limit).then(|| line.to_string())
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

        // Auto-paired brackets may be typed over, so they leave room too,
        // and the model writes its own instead of seeing them.
        let text = buffer("call()\nnext");
        let context = cursor_context(&text, Pos::new(0, 5), &limits(6)).unwrap();
        assert_eq!(context.line_suffix, ")");
        assert_eq!(context.input_suffix, "\nnext\n");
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
    fn echo_checks_and_prompt_share_the_clipped_suffix() {
        let text = buffer(&format!("a\r\n{}\r\n", "é".repeat(10000)));
        let limits = ContextLimits {
            max_line_chars: 3,
            ..limits(8)
        };
        let context = cursor_context(&text, Pos::new(0, 1), &limits).unwrap();
        assert_eq!(context.prompt, "a");
        assert_eq!(context.input_suffix, "\nééé\n\n");
        assert_eq!(context.next_lines, ["ééé", ""]);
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
