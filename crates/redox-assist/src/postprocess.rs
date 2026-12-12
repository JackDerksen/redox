//! Turning what the model wrote into something worth showing.
//!
//! Small models ramble: they repeat the code after the cursor, close blocks
//! that are already closed, and loop. Most of how good suggestions feel comes
//! from cutting that away.

use crate::backend::Completion;
use crate::context::{CursorContext, LineMode};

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

    // Don't repeat closing text that already follows the cursor.
    let rest = context.line_suffix.trim();
    if !rest.is_empty()
        && let [only] = lines.as_mut_slice()
        && let Some(kept) = only.strip_suffix(rest)
    {
        *only = kept.trim_end().to_string();
    }

    let text = lines.join("\n");
    let trimmed = text.trim();
    if trimmed.is_empty() || (!rest.is_empty() && rest.starts_with(trimmed)) {
        return None;
    }
    Some(text)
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
        }
    }

    const MULTI: LineMode = LineMode::Multi { max_lines: 8 };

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
        let ctx = context(")", &[], 0, LineMode::Single);
        assert_eq!(clean_completion("x)", &ctx).as_deref(), Some("x"));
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
