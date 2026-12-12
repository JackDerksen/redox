//! Turning what the model wrote into something worth showing.
//!
//! Small models ramble: they repeat the code after the cursor, close blocks
//! that are already closed, and loop. Most of how good suggestions feel comes
//! from cutting that away.

use crate::backend::Completion;
use crate::context::{CursorContext, LineMode, only_closers};

/// Turns the model's answer into the text to suggest, or `None` when nothing
/// useful is left: [`without_unfinished_line`] if the server cut it off, then
/// [`clean_completion`].
pub fn finish_completion(completion: &Completion, context: &CursorContext) -> Option<String> {
    let raw = if completion.cut_short {
        without_unfinished_line(&completion.text)
    } else {
        &completion.text
    };
    clean_completion(raw, context)
}

/// Cleans a raw completion, or returns `None` when nothing useful is left.
pub fn clean_completion(raw: &str, context: &CursorContext) -> Option<String> {
    let normalized = raw.replace("\r\n", "\n");
    let mut lines: Vec<&str> = normalized.split('\n').collect();
    lines.truncate(context.mode.max_lines());

    if matches!(context.mode, LineMode::Multi { .. }) {
        lines.truncate(block_end(&lines, context));
        lines.truncate(repetition_end(&lines));
    }

    let mut lines: Vec<String> = lines
        .iter()
        .map(|line| line.trim_end().to_string())
        .collect();
    while lines.len() > 1 && lines.last().is_some_and(|line| line.is_empty()) {
        lines.pop();
    }

    // Don't repeat text that already follows the cursor.
    let rest = context.line_suffix.trim();
    if only_closers(&context.line_suffix) {
        // Auto-paired brackets: the answer may type over them, but only if
        // its first line closes them, in order. Otherwise it stays on one
        // line and stops before closing something else.
        let first = &lines[0];
        if typed_over(first, context.line_suffix.trim_end()).is_none() {
            lines.truncate(1);
            if let Some(&start) = unopened_closers(&lines[0]).first() {
                lines[0].truncate(start);
                let trimmed = lines[0].trim_end().len();
                lines[0].truncate(trimmed);
            }
        }
    } else if !rest.is_empty()
        && let [only] = lines.as_mut_slice()
    {
        let kept = only.len() - overlap_with_rest(only, rest);
        only.truncate(kept);
        let trimmed = only.trim_end().len();
        only.truncate(trimmed);
    }

    let text = lines.join("\n");
    let trimmed = text.trim();
    if trimmed.is_empty() || (!rest.is_empty() && rest.starts_with(trimmed)) {
        return None;
    }
    Some(text)
}

/// How many bytes at the end of `line` repeat the start of `rest`, the code
/// after the cursor.
///
/// All of `rest` repeated always counts. Otherwise the repeat must start with
/// a closing bracket the answer never opened: after `push(` with `);` to
/// follow, the `);` of `x);` repeats it, but the `)` of `f()` closes `f(`.
fn overlap_with_rest(line: &str, rest: &str) -> usize {
    if line.ends_with(rest) {
        return rest.len();
    }
    unopened_closers(line)
        .into_iter()
        .find(|&start| rest.starts_with(&line[start..]))
        .map_or(0, |start| line.len() - start)
}

/// Byte offsets of the closing brackets in `line` that close nothing `line`
/// opened, so close brackets opened before it.
fn unopened_closers(line: &str) -> Vec<usize> {
    let mut open = 0usize;
    let mut unopened = Vec::new();
    for (index, c) in line.char_indices() {
        match c {
            '(' | '[' | '{' => open += 1,
            ')' | ']' | '}' if open == 0 => unopened.push(index),
            ')' | ']' | '}' => open -= 1,
            _ => {}
        }
    }
    unopened
}

/// Where `line`, a suggestion's first line, types over `closers`, the
/// brackets after the cursor: the offsets of its first unopened closing
/// brackets, if they are the same brackets in the same order.
fn typed_over(line: &str, closers: &str) -> Option<Vec<usize>> {
    let unopened = unopened_closers(line);
    let wanted: Vec<char> = closers.chars().collect();
    let offsets = unopened.get(..wanted.len())?.to_vec();
    offsets
        .iter()
        .zip(&wanted)
        .all(|(&offset, &closer)| line[offset..].starts_with(closer))
        .then_some(offsets)
}

/// The offsets in `text`, a cleaned suggestion, of the closing brackets that
/// type over the ones in `line_suffix`, the code after the cursor. Empty
/// unless that code is only closing brackets and the suggestion closes them.
pub fn brackets_typed_over(text: &str, line_suffix: &str) -> Vec<usize> {
    if !only_closers(line_suffix) {
        return Vec::new();
    }
    let first = text.split('\n').next().unwrap_or_default();
    typed_over(first, line_suffix.trim_end()).unwrap_or_default()
}

/// Where a cleaned answer goes when the context left loose spaces out of the
/// prompt: the text to insert at the cursor, and how many of the spaces just
/// before the cursor it replaces. The spaces the answer starts with are kept.
pub fn fit_to_spaces(text: &str, loose_spaces: &str) -> (String, usize) {
    let kept = text
        .bytes()
        .zip(loose_spaces.bytes())
        .take_while(|(a, b)| a == b)
        .count();
    (text[kept..].to_string(), loose_spaces.len() - kept)
}

/// Drops the last line of an answer the server cut off at a limit.
///
/// llama-server reports the same stop for its token limit, its time limit and
/// its indent rule (the answer left the cursor's block). The first two end
/// partway through a line; the third leaves that line's indent behind. In
/// each case the last line is not worth showing. An answer of one line stays:
/// half a line still completes what is being typed.
pub fn without_unfinished_line(raw: &str) -> &str {
    raw.rfind('\n').map_or(raw, |end| &raw[..end])
}

/// Where the suggestion leaves the cursor's block, or starts repeating the
/// code already below the cursor.
///
/// A line repeats the code below only when its indent matches too: the `}`
/// that closes a loop inside the suggestion is not the `}` under the cursor.
fn block_end(lines: &[&str], context: &CursorContext) -> usize {
    let next_code = context
        .next_lines
        .iter()
        .map(|line| line.trim_end())
        .find(|line| !line.trim().is_empty());
    for (index, line) in lines.iter().enumerate().skip(1) {
        if line.trim().is_empty() {
            continue;
        }
        let indent = line.chars().take_while(|c| matches!(c, ' ' | '\t')).count();
        if indent < context.indent || next_code == Some(line.trim_end()) {
            return index;
        }
    }
    lines.len()
}

/// Cuts a run of three or more identical lines down to its first line.
fn repetition_end(lines: &[&str]) -> usize {
    for index in 2..lines.len() {
        let line = lines[index].trim();
        if !line.is_empty() && lines[index - 1].trim() == line && lines[index - 2].trim() == line {
            return index - 1;
        }
    }
    lines.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn context(line_suffix: &str, next: &[&str], indent: usize, mode: LineMode) -> CursorContext {
        CursorContext {
            input_prefix: String::new(),
            prompt: String::new(),
            line_suffix: line_suffix.to_string(),
            input_suffix: String::new(),
            next_lines: next.iter().map(|line| line.to_string()).collect(),
            indent,
            mode,
            loose_spaces: String::new(),
        }
    }

    const MULTI: LineMode = LineMode::Multi { max_lines: 8 };

    #[test]
    fn repeats_of_the_code_after_the_cursor_are_dropped() {
        let ctx = context(") -> Self {", &[], 0, LineMode::Single);
        let clean = |raw| clean_completion(raw, &ctx);
        assert_eq!(clean("x: u32) -> Self {").as_deref(), Some("x: u32"));
        assert_eq!(clean("x: u32)").as_deref(), Some("x: u32"));
        assert_eq!(clean("x: u32) -> Self").as_deref(), Some("x: u32"));
        assert_eq!(clean("f()").as_deref(), Some("f()"), "closes its own call");
        assert_eq!(clean("f())").as_deref(), Some("f()"));
        let ctx = context(");", &[], 0, LineMode::Single);
        assert_eq!(clean_completion("a, b);", &ctx).as_deref(), Some("a, b"));
        assert_eq!(clean_completion(")", &ctx), None);
    }

    #[test]
    fn an_answer_keeps_the_loose_spaces_it_starts_with_and_replaces_the_rest() {
        assert_eq!(fit_to_spaces(" 42;", "   "), ("42;".to_string(), 2));
        assert_eq!(fit_to_spaces("42;", "  "), ("42;".to_string(), 2));
        assert_eq!(fit_to_spaces("  // done", "  "), ("// done".to_string(), 0));
        assert_eq!(fit_to_spaces("42;", ""), ("42;".to_string(), 0));
    }

    #[test]
    fn single_line_keeps_only_the_first_line() {
        let ctx = context("", &[], 0, LineMode::Single);
        assert_eq!(
            clean_completion("foo();  \nbar();", &ctx).as_deref(),
            Some("foo();")
        );
    }

    #[test]
    fn drops_closing_text_already_after_the_cursor() {
        let ctx = context(");", &[], 0, LineMode::Single);
        assert_eq!(clean_completion("a, b);", &ctx).as_deref(), Some("a, b"));
        assert_eq!(clean_completion(")", &ctx), None);
        assert_eq!(clean_completion(");", &ctx), None);
        let ctx = context("))", &[], 0, LineMode::Single);
        assert_eq!(clean_completion("x)", &ctx).as_deref(), Some("x"));
    }

    #[test]
    fn answers_may_type_over_auto_paired_brackets() {
        // `func (|)`: the answer closes the `(` itself, and may go on.
        let ctx = context(")", &[], 0, LineMode::Multi { max_lines: 6 });
        let answer = "ls *LetStatement) String() string {\n\treturn \"\"\n}";
        let text = clean_completion(answer, &ctx).unwrap();
        assert_eq!(text, answer);
        assert_eq!(brackets_typed_over(&text, ")"), vec![16]);
        assert_eq!(clean_completion("x)", &ctx).as_deref(), Some("x)"));
        assert_eq!(clean_completion(")", &ctx), None);

        // An answer that doesn't close them stays on one line, before the
        // first bracket it doesn't open.
        let text = clean_completion("a, b\nmore", &ctx).unwrap();
        assert_eq!(text, "a, b");
        assert!(brackets_typed_over(&text, ")").is_empty());
        let ctx = context("])", &[], 0, LineMode::Multi { max_lines: 6 });
        assert_eq!(clean_completion("0) + 1])", &ctx).as_deref(), Some("0"));
        assert_eq!(brackets_typed_over("i]).len()", "])"), vec![1, 2]);
        assert!(brackets_typed_over("i])", "x)").is_empty());
    }

    #[test]
    fn rejects_empty_and_whitespace() {
        let ctx = context("", &[], 0, LineMode::Single);
        assert_eq!(clean_completion("", &ctx), None);
        assert_eq!(clean_completion("   ", &ctx), None);
        let ctx = context("", &[], 0, MULTI);
        assert_eq!(clean_completion("\n\n  \n", &ctx), None);
    }

    #[test]
    fn multi_line_stops_where_the_block_ends() {
        let ctx = context("", &["", "fn next() {}"], 4, MULTI);
        let raw = "let a = 1;\n    let b = 2;\n}\n\nfn other() {}";
        assert_eq!(
            clean_completion(raw, &ctx).as_deref(),
            Some("let a = 1;\n    let b = 2;")
        );
    }

    #[test]
    fn multi_line_stops_before_repeating_the_code_below() {
        let ctx = context("", &["", "    return total;", "}"], 4, MULTI);
        let raw = "\n    total += x;\n    return total;\n}";
        assert_eq!(
            clean_completion(raw, &ctx).as_deref(),
            Some("\n    total += x;")
        );
    }

    #[test]
    fn a_nested_closing_brace_is_not_the_one_below_the_cursor() {
        let ctx = context("", &["}", "", "fn main() {"], 4, MULTI);
        let raw = "for word in words {\n        count += 1;\n    }\n    count\n}\nfn main() {";
        assert_eq!(
            clean_completion(raw, &ctx).as_deref(),
            Some("for word in words {\n        count += 1;\n    }\n    count")
        );
    }

    #[test]
    fn a_closing_brace_at_the_blocks_own_indent_is_kept() {
        let ctx = context("", &[], 0, MULTI);
        let raw = "\n    body();\n}";
        assert_eq!(
            clean_completion(raw, &ctx).as_deref(),
            Some("\n    body();\n}")
        );
    }

    #[test]
    fn multi_line_respects_max_lines_and_trailing_blanks() {
        let ctx = context("", &[], 0, LineMode::Multi { max_lines: 2 });
        assert_eq!(clean_completion("a\nb\nc", &ctx).as_deref(), Some("a\nb"));
        let ctx = context("", &[], 0, MULTI);
        assert_eq!(clean_completion("a\n\n\n", &ctx).as_deref(), Some("a"));
    }

    #[test]
    fn cuts_loops() {
        let ctx = context("", &[], 0, MULTI);
        let raw = "x += 1;\nx += 1;\nx += 1;\nx += 1;";
        assert_eq!(clean_completion(raw, &ctx).as_deref(), Some("x += 1;"));
        let raw = "a\na\nb";
        assert_eq!(clean_completion(raw, &ctx).as_deref(), Some("a\na\nb"));
    }

    #[test]
    fn a_cut_off_answer_ends_at_its_last_whole_line() {
        // The token and time limits stop partway through a line.
        assert_eq!(without_unfinished_line("a();\n    b(1, "), "a();");
        // The indent rule leaves the indent of the line it removed.
        assert_eq!(without_unfinished_line("return 1;\n    "), "return 1;");
        assert_eq!(without_unfinished_line("a();\nb();\n"), "a();\nb();");
        assert_eq!(
            without_unfinished_line("let total = a +"),
            "let total = a +"
        );
        assert_eq!(without_unfinished_line(""), "");
    }

    #[test]
    fn normalizes_crlf() {
        let ctx = context("", &[], 0, MULTI);
        assert_eq!(clean_completion("a\r\nb", &ctx).as_deref(), Some("a\nb"));
    }
}
