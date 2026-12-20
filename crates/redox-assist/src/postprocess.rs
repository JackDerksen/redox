//! Trim echoes, repeated lines, and incomplete blocks from model output.

use crate::backend::Completion;
use crate::context::{CursorContext, LineMode, only_closers};

/// Discard unfinished lines and balance any brackets left open by truncation.
pub fn finish_completion(completion: &Completion, context: &CursorContext) -> Option<String> {
    let raw = if completion.cut_short {
        without_unfinished_line(&completion.text)
    } else {
        &completion.text
    };
    clean(raw, context, completion.cut_short)
}

/// Only expose lines that will survive final cleanup. Another repeat can
/// collapse a run, and truncation can remove a trailing opener.
pub fn finish_partial_completion(
    completion: &Completion,
    context: &CursorContext,
) -> Option<String> {
    let raw = without_unfinished_line(&completion.text);
    let text = clean(raw, context, false)?;
    let mut lines: Vec<&str> = text.split('\n').collect();
    if let [.., before, last] = lines.as_slice()
        && !last.trim().is_empty()
        && last == before
    {
        lines.pop();
    }
    trim_empty_blocks(&mut lines, context);
    let shown = lines.join("\n");
    (!shown.trim().is_empty()).then_some(shown)
}

/// Stop streaming once further lines cannot change the suggestion.
pub fn completion_ended(text: &str, context: &CursorContext) -> bool {
    if !matches!(context.mode, LineMode::Multi { .. }) {
        return false;
    }
    let normalized = text.replace("\r\n", "\n");
    let mut lines: Vec<&str> = normalized.split('\n').collect();
    // The line still arriving.
    lines.pop();
    // A rule that ends the answer before its last whole line stands: a line
    // still to come can only end it later.
    let (end, why) = multi_line_end(&lines, context);
    why != End::Answer && end < lines.len()
}

/// Cleans a raw completion, or returns `None` when nothing useful is left.
pub fn clean_completion(raw: &str, context: &CursorContext) -> Option<String> {
    clean(raw, context, false)
}

/// [`clean_completion`], closing the brackets an answer left open if it was
/// `cut_short`.
fn clean(raw: &str, context: &CursorContext, cut_short: bool) -> Option<String> {
    let normalized = raw.replace("\r\n", "\n");
    let mut lines: Vec<&str> = normalized.split('\n').collect();
    let mut why = End::Answer;
    if matches!(context.mode, LineMode::Multi { .. }) {
        let (end, reason) = multi_line_end(&lines, context);
        lines.truncate(end);
        why = reason;
    } else {
        lines.truncate(1);
    }

    let mut lines: Vec<String> = lines
        .iter()
        .map(|line| line.trim_end().to_string())
        .collect();
    while lines.len() > 1 && lines.last().is_some_and(|line| line.is_empty()) {
        lines.pop();
    }
    if why == End::Limit || (why == End::Answer && cut_short) {
        close_unfinished(&mut lines, context);
    }

    // Don't repeat text that already follows the cursor.
    let rest = context.line_suffix.trim();
    if only_closers(&context.line_suffix) {
        // The matching closer may be several lines below the cursor, as
        // when filling in a function body inside an auto-paired {}.
        if typed_over(&lines.join("\n"), rest).is_none() {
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

/// Byte offsets of closers whose opener precedes the answer. Carry the
/// nesting depth across lines, but end line comments at each newline.
pub(crate) fn unopened_closers(text: &str) -> Vec<usize> {
    let mut depth = 0usize;
    let mut unopened = Vec::new();
    let mut start = 0;
    for line in text.split('\n') {
        for (offset, c) in code_brackets(line) {
            match c {
                '(' | '[' | '{' => depth += 1,
                _ if depth == 0 => unopened.push(start + offset),
                _ => depth -= 1,
            }
        }
        start += line.len() + 1;
    }
    unopened
}

/// Only type over a suffix if all its closers match in order.
fn typed_over(text: &str, closers: &str) -> Option<Vec<usize>> {
    let mut offsets = unopened_closers(text);
    offsets.truncate(closers.len()); // only ASCII brackets
    offsets
        .iter()
        .map(|&at| text.as_bytes()[at])
        .eq(closers.bytes())
        .then_some(offsets)
}

/// The offsets of the brackets the suggestion takes over from the buffer.
pub fn brackets_typed_over(text: &str, line_suffix: &str) -> Vec<usize> {
    if !only_closers(line_suffix) {
        return Vec::new();
    }
    typed_over(text, line_suffix.trim_end()).unwrap_or_default()
}

/// Reconcile leading whitespace with spaces omitted from the prompt.
pub fn fit_to_spaces(text: &str, loose_spaces: &str) -> (String, usize) {
    let kept = text
        .bytes()
        .zip(loose_spaces.bytes())
        .take_while(|(a, b)| a == b)
        .count();
    (text[kept..].to_string(), loose_spaces.len() - kept)
}

/// Token, time, and indentation limits can all leave an incomplete last line.
/// Keep a partial first line because it can still complete the current word.
pub fn without_unfinished_line(raw: &str) -> &str {
    raw.rfind('\n').map_or(raw, |end| &raw[..end])
}

/// Why a suggestion of several lines ends where it does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum End {
    /// The answer itself ends there.
    Answer,
    /// It reached the most lines a suggestion may take to finish a block.
    Limit,
    /// It is done: it left the cursor's block, started repeating the code
    /// below or itself, or finished what it started.
    Done,
}

/// The earliest stopping rule wins so later chunks cannot retract visible lines.
fn multi_line_end(lines: &[&str], context: &CursorContext) -> (usize, End) {
    let mut depths = Vec::with_capacity(lines.len());
    scan_brackets(lines, &context.prompt, |_, stack| depths.push(stack.len()));
    let end = [
        block_end(lines, context),
        repetition_end(lines, &depths),
        scope_end(lines, &depths, context),
    ]
    .into_iter()
    .min()
    .unwrap_or(lines.len());
    let limit = context.mode.block_lines();
    if limit < end {
        (limit, End::Limit)
    } else if end < lines.len() {
        (end, End::Done)
    } else {
        (end, End::Answer)
    }
}

/// Finish the block opened by the cursor line. Otherwise, stop at the
/// first balanced line at or beyond `max_lines`.
fn scope_end(lines: &[&str], depths: &[usize], context: &CursorContext) -> usize {
    let Some(first) = lines.first() else {
        return 0;
    };
    let closes_after = |from: usize| {
        depths
            .iter()
            .enumerate()
            .skip(from)
            .find(|(_, depth)| **depth == 0)
            .map_or(lines.len(), |(index, _)| index + 1)
    };
    if depths[0] != 0 {
        return closes_after(0);
    }
    if opens_indented_block(&format!("{}{first}", context.prompt)) {
        return lines
            .iter()
            .enumerate()
            .skip(1)
            .find(|(_, line)| !line.trim().is_empty() && indent_width(line) <= context.indent)
            .map_or(lines.len(), |(index, _)| index);
    }
    closes_after(context.mode.max_lines() - 1)
}

/// Whether `line` ends in a `:` that starts an indented block, as `def`,
/// `if` and `class` lines do in Python and `case` lines do in C.
fn opens_indented_block(line: &str) -> bool {
    let code = &line[..code_end(line)];
    code.trim_end().ends_with(':')
}

/// Leading spaces and tabs, as [`CursorContext::indent`] counts them.
fn indent_width(line: &str) -> usize {
    line.chars().take_while(|c| matches!(c, ' ' | '\t')).count()
}

/// A bracket left open, with the line of the answer that opened it: `None`
/// for the cursor line before the cursor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Open {
    closer: char,
    line: Option<usize>,
}

/// Visit the stack after each line without copying it for every line.
///
/// The answer's first line continues `prompt`, the cursor line before the
/// cursor, so brackets open there count too. A closing bracket with nothing
/// open closes something before the cursor line, and is left out.
fn scan_brackets(
    lines: &[impl AsRef<str>],
    prompt: &str,
    mut after: impl FnMut(usize, &[Open]),
) -> Vec<Open> {
    let mut stack = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        let line = line.as_ref();
        let first;
        let (text, from_answer) = if index == 0 {
            first = format!("{prompt}{line}");
            (first.as_str(), prompt.len())
        } else {
            (line, 0)
        };
        for (offset, bracket) in code_brackets(text) {
            let closer = match bracket {
                '(' => ')',
                '[' => ']',
                '{' => '}',
                _ => {
                    stack.pop();
                    continue;
                }
            };
            stack.push(Open {
                closer,
                line: (offset >= from_answer).then_some(index),
            });
        }
        after(index, &stack);
    }
    stack
}

/// The brackets in a line of code, with their byte offsets, leaving out
/// those in strings, character literals and line comments.
///
/// It doesn't know the language, so it only knows the common forms: `"…"`
/// and `` `…` `` strings, `'x'` and `'\n'` characters, and `//` and `# `
/// comments. A lifetime like `'a` is not a quote.
fn code_brackets(line: &str) -> Vec<(usize, char)> {
    let code = &line[..code_end(line)];
    let mut found = Vec::new();
    let mut chars = code.char_indices().peekable();
    while let Some((offset, c)) = chars.next() {
        match c {
            '"' | '`' => {
                while let Some((_, inner)) = chars.next() {
                    if inner == '\\' {
                        chars.next();
                    } else if inner == c {
                        break;
                    }
                }
            }
            '\'' => {
                if let Some(length) = char_literal(&code[offset..]) {
                    while chars.peek().is_some_and(|&(at, _)| at < offset + length) {
                        chars.next();
                    }
                }
            }
            '(' | '[' | '{' | ')' | ']' | '}' => found.push((offset, c)),
            _ => {}
        }
    }
    found
}

/// The length in bytes of the character literal `text` starts with, as
/// `'x'` or `'\n'`, or `None` if its quote starts something else.
fn char_literal(text: &str) -> Option<usize> {
    let mut inner = text.char_indices().skip(1);
    match inner.next()? {
        (_, '\\') => {
            inner.next()?;
            inner
                .find(|&(_, c)| c == '\'')
                .map(|(at, quote)| at + quote.len_utf8())
        }
        (_, '\'') => None,
        _ => match inner.next()? {
            (at, '\'') => Some(at + 1),
            _ => None,
        },
    }
}

/// Where the code on `line` ends: at a `//` comment, or a `#` comment that
/// starts the line or follows a space, outside strings.
fn code_end(line: &str) -> usize {
    let mut quote = None;
    let mut escaped = false;
    let mut previous = ' ';
    for (offset, c) in line.char_indices() {
        if let Some(open) = quote {
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == open {
                quote = None;
            }
        } else if c == '"' || c == '`' {
            quote = Some(c);
        } else {
            let rest = &line[offset + c.len_utf8()..];
            let comment = match c {
                '/' => rest.starts_with('/'),
                '#' => previous.is_whitespace() && (rest.is_empty() || rest.starts_with(' ')),
                _ => false,
            };
            if comment {
                return offset;
            }
        }
        previous = c;
    }
    line.len()
}

/// A generation limit can drop several nested headers at once. Hold
/// them all back in the preview until their body arrives.
fn trim_empty_blocks(lines: &mut Vec<impl AsRef<str>>, context: &CursorContext) {
    if lines.len() <= 1 {
        return;
    }
    let mut keep = 1;
    scan_brackets(lines, &context.prompt, |index, stack| {
        if !lines[index].as_ref().is_empty()
            && !stack.last().is_some_and(|open| open.line == Some(index))
        {
            keep = index + 1;
        }
    });
    lines.truncate(keep);
}

/// Closes the brackets an answer cut off at a limit left open, so a
/// suggestion never leaves a block unfinished. Each closing bracket goes on
/// a line of its own, at the indent of the line that opened it; brackets
/// opened on the same line close together, as `})`.
///
/// A last line that opens a bracket with nothing in it yet is dropped first,
/// rather than closed empty. Brackets open before the cursor stay open: the
/// code below may close them already. An answer of one line is left alone,
/// since half a line still completes what is being typed.
fn close_unfinished(lines: &mut Vec<String>, context: &CursorContext) {
    trim_empty_blocks(lines, context);
    if lines.len() < 2 {
        return;
    }
    let mut open = scan_brackets(lines, &context.prompt, |_, _| {});
    open.retain(|open| open.line.is_some());
    let cursor_indent: String = context
        .prompt
        .chars()
        .take_while(|c| matches!(c, ' ' | '\t'))
        .collect();
    while let Some(innermost) = open.pop() {
        let mut closing = String::from(innermost.closer);
        while open.last().is_some_and(|open| open.line == innermost.line) {
            closing.extend(open.pop().map(|open| open.closer));
        }
        let indent = match innermost.line {
            Some(0) | None => cursor_indent.clone(),
            Some(line) => lines[line]
                .chars()
                .take_while(|c| matches!(c, ' ' | '\t'))
                .collect(),
        };
        lines.push(format!("{indent}{closing}"));
    }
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
fn repetition_end(lines: &[&str], depths: &[usize]) -> usize {
    for index in 2..lines.len() {
        // Three consecutive braces can legitimately finish nested blocks.
        if depths[index] < depths[index - 1] {
            continue;
        }
        let line = lines[index].trim_end();
        if !line.is_empty()
            && lines[index - 1].trim_end() == line
            && lines[index - 2].trim_end() == line
        {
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
    fn an_answer_still_arriving_only_shows_what_the_whole_answer_keeps() {
        let ctx = context("", &["}"], 4, LineMode::Multi { max_lines: 8 });
        let arriving = |text: &str| {
            let completion = Completion {
                text: text.to_string(),
                cut_short: false,
                timings: None,
            };
            finish_partial_completion(&completion, &ctx)
        };
        assert_eq!(
            arriving("a();\n    b"),
            Some("a();".to_string()),
            "b is unfinished"
        );
        assert_eq!(
            arriving("a();"),
            Some("a();".to_string()),
            "half a first line shows"
        );
        // Two equal lines may become three, which cleaning cuts back to one.
        let whole = "a();\n    x();\n    x();\n    x();\n";
        let mut shown = Vec::new();
        for end in 1..=whole.len() {
            if let Some(text) = arriving(&whole[..end]) {
                shown.push(text);
            }
        }
        let finished = clean_completion(whole, &ctx).unwrap();
        assert_eq!(finished, "a();\n    x();");
        assert!(
            shown.iter().all(|text| finished.starts_with(text.as_str())),
            "{shown:?} should only lead up to {finished:?}"
        );
    }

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
    fn auto_pairs_can_close_on_later_lines() {
        let ctx = CursorContext {
            prompt: "outer([".to_string(),
            ..context("])", &[], 0, MULTI)
        };
        let answer = "\n    inner([\n        \"é]\", // ]\n    ]),\n])";
        assert_eq!(clean_completion(answer, &ctx).as_deref(), Some(answer));
        assert_eq!(
            brackets_typed_over(answer, "])"),
            [answer.len() - 2, answer.len() - 1]
        );
        assert_eq!(clean_completion("\n    inner(),\n)", &ctx), None);
    }

    #[test]
    fn nested_closers_are_not_a_repetition_loop() {
        let ctx = typed("fn ", &[], 8);
        let answer = "run() {\n    if ready {\n        for x in xs {\n            go(x);\n        }\n    }\n}";
        assert_eq!(clean_completion(answer, &ctx).as_deref(), Some(answer));
    }

    #[test]
    fn a_stream_holds_back_all_trailing_empty_blocks() {
        let ctx = typed("fn ", &[], 8);
        let answer = "run() {\n    go();\n    if ready {\n        for x in xs {\n";
        let partial = Completion {
            text: answer.into(),
            cut_short: true,
            timings: None,
        };
        let shown = finish_partial_completion(&partial, &ctx).unwrap();
        assert_eq!(shown, "run() {\n    go();");
        assert!(
            finish_completion(&partial, &ctx)
                .unwrap()
                .starts_with(&shown)
        );
    }

    #[test]
    fn literal_brackets_do_not_consume_auto_pairs() {
        let ctx = context(")", &[], 0, MULTI);
        for literal in [r#""ü)""#, "')'", "`)`", "x // )"] {
            assert_eq!(clean_completion(literal, &ctx).as_deref(), Some(literal));
            assert!(brackets_typed_over(literal, ")").is_empty());
        }
        let answer = r#""(", ")");"#;
        assert_eq!(clean_completion(answer, &ctx).as_deref(), Some(answer));
        assert_eq!(brackets_typed_over(answer, ")"), vec![answer.len() - 2]);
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
        let raw = "let mut count = 0;\n    for word in words {\n        count += 1;\n    }\n    count\n}\nfn main() {";
        assert_eq!(
            clean_completion(raw, &ctx).as_deref(),
            Some(
                "let mut count = 0;\n    for word in words {\n        count += 1;\n    }\n    count"
            )
        );
    }

    /// A context whose cursor line, before the cursor, is `prompt`.
    fn typed(prompt: &str, next: &[&str], max_lines: usize) -> CursorContext {
        let indent = prompt
            .chars()
            .take_while(|c| matches!(c, ' ' | '\t'))
            .count();
        CursorContext {
            prompt: prompt.to_string(),
            ..context("", next, indent, LineMode::Multi { max_lines })
        }
    }

    fn finish(raw: &str, cut_short: bool, context: &CursorContext) -> Option<String> {
        let completion = Completion {
            text: raw.to_string(),
            cut_short,
            timings: None,
        };
        finish_completion(&completion, context)
    }

    #[test]
    fn a_block_the_cursor_line_opens_is_written_to_its_end() {
        // Longer than max_lines, and the model would go on to the next one.
        let ctx = typed("func (ls *", &[], 4);
        let raw = "LetStatement) String() string {\n\tvar out bytes.Buffer\n\n\tout.WriteString(ls.Name.String())\n\tif ls.Value != nil {\n\t\tout.WriteString(ls.Value.String())\n\t}\n\treturn out.String()\n}\n\nfunc (ls *LetStatement) TokenLiteral() string {\n\treturn ls.Token.Literal\n}";
        let whole = "LetStatement) String() string {\n\tvar out bytes.Buffer\n\n\tout.WriteString(ls.Name.String())\n\tif ls.Value != nil {\n\t\tout.WriteString(ls.Value.String())\n\t}\n\treturn out.String()\n}";
        assert_eq!(clean_completion(raw, &ctx).as_deref(), Some(whole));

        // A block opened before the cursor counts too.
        let ctx = typed("    if ready {", &[], 8);
        let raw = "\n        go();\n    }\n    done();";
        assert_eq!(
            clean_completion(raw, &ctx).as_deref(),
            Some("\n        go();\n    }")
        );
    }

    #[test]
    fn a_python_block_the_cursor_line_opens_is_written_to_its_end() {
        let ctx = typed("def total(xs", &[], 2);
        let raw = "):\n    t = 0\n    for x in xs:\n        t += x\n    return t\n\ndef mean(xs):\n    pass";
        assert_eq!(
            clean_completion(raw, &ctx).as_deref(),
            Some("):\n    t = 0\n    for x in xs:\n        t += x\n    return t")
        );
    }

    #[test]
    fn past_max_lines_a_suggestion_runs_on_until_its_brackets_close() {
        let ctx = typed("    ", &[], 2);
        let raw = "let a = 1;\n    let v = vec![\n        1,\n        2,\n    ];\n    let b = 2;";
        assert_eq!(
            clean_completion(raw, &ctx).as_deref(),
            Some("let a = 1;\n    let v = vec![\n        1,\n        2,\n    ];")
        );
        // A suggestion that never opens anything stops at max_lines.
        let raw = "a();\n    b();\n    c();";
        assert_eq!(
            clean_completion(raw, &ctx).as_deref(),
            Some("a();\n    b();")
        );
    }

    #[test]
    fn a_suggestion_cut_off_inside_its_brackets_closes_them() {
        // The server stopped it at a limit.
        let ctx = typed("func (ls *", &[], 8);
        let raw = "LetStatement) String() string {\n\tvar out bytes.Buffer\n\tif ls.Value != nil {\n\t\tout.WriteString(ls.Value.String())\n\t\tout.Wri";
        assert_eq!(
            finish(raw, true, &ctx).as_deref(),
            Some(
                "LetStatement) String() string {\n\tvar out bytes.Buffer\n\tif ls.Value != nil {\n\t\tout.WriteString(ls.Value.String())\n\t}\n}"
            )
        );
        // A block it only just opened is dropped rather than closed empty.
        let raw = "LetStatement) String() string {\n\tvar out bytes.Buffer\n\n\tif ls.Value != nil {\n\t\tout.Wri";
        assert_eq!(
            finish(raw, true, &ctx).as_deref(),
            Some("LetStatement) String() string {\n\tvar out bytes.Buffer\n}")
        );
        // Brackets opened on one line close together.
        let ctx = typed("  ", &[], 8);
        let raw = "items.forEach((item) => {\n    use(item);\n    mo";
        assert_eq!(
            finish(raw, true, &ctx).as_deref(),
            Some("items.forEach((item) => {\n    use(item);\n  })")
        );
        // An answer that ends by itself is trusted: the code below may close
        // what it opens.
        let raw = "if x {\n    y();";
        assert_eq!(
            finish(raw, false, &ctx).as_deref(),
            Some("if x {\n    y();")
        );
        // So are brackets opened before the cursor, and a lone line.
        let ctx = typed("fn f() {", &[], 8);
        assert_eq!(
            finish("\n    a();\n    b", true, &ctx).as_deref(),
            Some("\n    a();")
        );
        let ctx = typed("let v = ", &[], 8);
        assert_eq!(
            finish("vec![1, 2", true, &ctx).as_deref(),
            Some("vec![1, 2")
        );
    }

    #[test]
    fn a_suggestion_too_long_to_finish_its_block_closes_it() {
        let ctx = typed("fn ", &[], 1);
        // block_lines is 4: the header and three lines of its body.
        let raw = "f() {\n    a();\n    b();\n    c();\n    d();\n}";
        assert_eq!(
            finish(raw, false, &ctx).as_deref(),
            Some("f() {\n    a();\n    b();\n    c();\n}")
        );
    }

    #[test]
    fn brackets_in_strings_characters_and_comments_do_not_count() {
        let ctx = typed("fn ", &[], 8);
        let raw = "f() {\n    let a = \"{(\";\n    let b = '{';\n    let c = '\\'';\n    // {\n    g::<'a>(x)\n}\nfn next() {}";
        assert_eq!(
            clean_completion(raw, &ctx).as_deref(),
            Some(
                "f() {\n    let a = \"{(\";\n    let b = '{';\n    let c = '\\'';\n    // {\n    g::<'a>(x)\n}"
            )
        );
        assert_eq!(char_literal("'x' + 1"), Some(3));
        assert_eq!(char_literal("'\\n'"), Some(4));
        assert_eq!(char_literal("'a>(x)"), None);
        assert_eq!(code_end("x = 1 # note ("), 6);
        assert_eq!(code_end("#[derive(Debug)]"), 16);
        assert_eq!(code_end("s = \"// not\" // yes"), 13);
    }

    #[test]
    fn an_answer_ends_once_the_rest_could_not_change_it() {
        let ctx = typed("fn ", &[], 8);
        assert!(!completion_ended("f() {\n    a();\n", &ctx));
        assert!(
            !completion_ended("f() {\n    a();\n}\n", &ctx),
            "the line closing it may still start a run of three"
        );
        assert!(completion_ended("f() {\n    a();\n}\n\n", &ctx));
        assert!(completion_ended("f() {\n    a();\n}\n\nfn g", &ctx));
        let ctx = typed("", &[], 2);
        assert!(!completion_ended("a();\nb();\n", &ctx));
        assert!(completion_ended("a();\nb();\nc();\n", &ctx));
        let ctx = context("", &[], 0, LineMode::Single);
        assert!(!completion_ended("a();\nb();\nc();\n", &ctx));
    }

    #[test]
    fn a_block_still_arriving_only_grows() {
        // Every partial view leads up to what the whole answer shows, whether
        // the answer finishes its block or is cut off inside it.
        let ctx = typed("func (ls *", &[], 3);
        let whole = "LetStatement) String() string {\n\tvar out bytes.Buffer\n\n\tif ls.Value != nil {\n\t\tout.WriteString(ls.Value.String())\n\t}\n\treturn out.String()\n}\n\nfunc next";
        for cut in (1..=whole.len()).filter(|&end| whole.is_char_boundary(end)) {
            let arrived = &whole[..cut];
            let Some(finished) = finish(arrived, true, &ctx) else {
                continue;
            };
            for end in (1..=cut).filter(|&end| whole.is_char_boundary(end)) {
                let partial = Completion {
                    text: whole[..end].to_string(),
                    cut_short: false,
                    timings: None,
                };
                if let Some(shown) = finish_partial_completion(&partial, &ctx) {
                    assert!(
                        finished.starts_with(&shown),
                        "{shown:?} was shown, but cut off at {cut} the answer is {finished:?}"
                    );
                }
            }
        }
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
