//! Fixes: small corrections to lines near the cursor, for spacing, typos,
//! long lines and diagnostics.
//!
//! A fix asks for a line the way a suggestion asks for new code: the line is
//! left out, and the model fills the gap between the code before and after
//! it, reading the old line from a comment just above the gap. A small model
//! rarely gives the line back with only a typo fixed: it tidies other things
//! as it goes. So the answer is a reference, not a replacement. The old line
//! is kept, and only edits that cannot change what the code does are taken
//! from the answer: a word a letter or two from the old one, where the old one
//! is used nowhere nearby ([`FixKind::Typo`]), and spacing between tokens both
//! sides share ([`FixKind::Spacing`]). Words the model adds or drops are
//! ignored.
//!
//! The model tends to copy a misspelt name from the old line rather than fix
//! it, so the file's own words are checked too: a word used nowhere else in
//! the file, a letter or two from exactly one word that is, may be a typo for
//! it. Such a word may as well be a name from another file, so a second
//! request asks for the line without showing it, and the typo is fixed only
//! if the model writes the word the file suggests. A line longer than the
//! file's other lines allow is broken inside its brackets ([`FixKind::Wrap`]),
//! without the model.
//!
//! A fix for a diagnostic is different: changing the code is the point. The
//! diagnostic goes in a comment above the gap, and the model's lines replace
//! the old ones, within a bound on their number.

use std::collections::HashSet;
use std::ops::Range;

use redox_core::TextBuffer;

use crate::context::{ContextLimits, CursorContext, LineMode, clipped_line, full_line};

/// The most lines one fix rewrites.
pub const MAX_FIX_LINES: usize = 8;

/// How many lines a diagnostic fix may add.
const EXTRA_LINES: usize = 2;

/// Lines after a fix that a rewrite repeating them is cut at.
const ECHO_LINES: usize = 3;

/// The most words a typo fix may change.
const MAX_TYPOS: usize = 2;

/// Bound the vocabulary scan on the editor thread. In larger buffers skip
/// typo guesses rather than treating an unseen identifier as misspelt.
const MAX_VOCABULARY_BYTES: usize = 512 * 1024;

/// Line widths a file may keep to, narrowest first.
const STANDARD_WIDTHS: [usize; 4] = [80, 88, 100, 120];

/// Keywords of common languages, never taken for typos of the names around
/// them.
const KEYWORDS: [&str; 52] = [
    "async", "await", "break", "const", "continue", "crate", "else", "enum", "extern", "false",
    "impl", "loop", "match", "move", "return", "self", "Self", "static", "struct", "super",
    "trait", "true", "type", "unsafe", "where", "while", "yield", "case", "catch", "class",
    "default", "delete", "elif", "except", "export", "final", "finally", "from", "function",
    "import", "lambda", "None", "null", "pass", "raise", "switch", "this", "throw", "True",
    "False", "void", "with",
];

/// The words an import line starts with. The names it brings in are new to
/// the file, so they are never taken for typos.
const IMPORTING: [&str; 7] = [
    "use", "import", "from", "include", "require", "mod", "extern",
];

/// Words after which a new name is declared, so an unknown word there is no
/// typo.
const DECLARING: [&str; 15] = [
    "let", "mut", "fn", "const", "static", "struct", "enum", "trait", "type", "mod", "pub", "def",
    "class", "var", "function",
];

/// The largest alignment of old and new tokens worth working out.
const MAX_ALIGN_CELLS: usize = 1 << 20;

/// What a fix changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FixKind {
    /// Spaces only.
    Spacing,
    /// A misspelt word or two.
    Typo,
    /// A long line broken in its brackets.
    Wrap,
    /// Whatever the model changed to answer a diagnostic.
    Diagnostic,
}

impl FixKind {
    /// A short description for the preview.
    pub fn label(self) -> &'static str {
        match self {
            Self::Spacing => "fix spacing",
            Self::Typo => "fix typo",
            Self::Wrap => "wrap line",
            Self::Diagnostic => "fix diagnostic",
        }
    }
}

/// The lines to look at, and the diagnostic to fix there, if any.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FixTarget {
    pub lines: Range<usize>,
    pub diagnostic: Option<String>,
}

/// A rewrite of `old.len()` lines from `start_line`, ready to show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fix {
    pub buffer_key: u64,
    /// The buffer's edit version. The fix only applies to it.
    pub version: u64,
    pub start_line: usize,
    /// The lines as they are.
    pub old: Vec<String>,
    /// What replaces them.
    pub new: Vec<String>,
    pub kind: FixKind,
    /// Whether a typo or spacing fix also breaks the line.
    pub wrapped: bool,
}

impl Fix {
    /// The line after the last one replaced.
    pub fn end_line(&self) -> usize {
        self.start_line + self.old.len()
    }

    pub fn covers(&self, line: usize) -> bool {
        (self.start_line..self.end_line()).contains(&line)
    }

    /// The replacement, lines joined.
    pub fn text(&self) -> String {
        self.new.join("\n")
    }

    /// What the fix does, for the preview.
    pub fn label(&self) -> String {
        if self.wrapped && self.kind != FixKind::Wrap {
            format!("{}, {}", self.kind.label(), FixKind::Wrap.label())
        } else {
            self.kind.label().to_string()
        }
    }

    /// Which characters differ: for each old line, the characters the fix
    /// removes, and for each new line, the ones it adds.
    pub fn changes(&self) -> (Vec<Vec<bool>>, Vec<Vec<bool>>) {
        let old: Vec<char> = self.old.join("\n").chars().collect();
        let new: Vec<char> = self.new.join("\n").chars().collect();
        let (removed, added) = char_changes(&old, &new);
        (split_lines(&old, &removed), split_lines(&new, &added))
    }
}

/// What a fix request needs to turn the model's answer into a fix.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FixPlan {
    /// The file's path as requests name it.
    pub(crate) path: String,
    pub start_line: usize,
    /// The lines as they were when asked.
    pub old: Vec<String>,
    /// The rest of the file, where a misspelt word would not appear.
    nearby: Option<String>,
    diagnostic: bool,
    /// The width a long line is broken at, and the indent its parts take.
    wrap: Option<(usize, String)>,
    /// Words of the old lines that may be typos, as byte ranges of the lines
    /// joined, and the word of the file each may be a typo for.
    candidates: Vec<(Range<usize>, String)>,
    /// The request that asks for the lines without showing them, to confirm
    /// `candidates`. `None` when there are none.
    blind: Option<CursorContext>,
    /// The line comment an answer may start by echoing back, unless the old
    /// lines are a comment themselves.
    echo: Option<&'static str>,
}

impl FixPlan {
    /// The second request to send once the first has answered, if any: it
    /// asks for the lines without showing them, to confirm typos only the
    /// file's words suggest.
    pub fn confirmation(&self) -> Option<&CursorContext> {
        self.blind.as_ref()
    }

    /// The fix the model's cleaned `answer` to `context` makes, if any, with
    /// `blind`, the answer to [`FixPlan::confirmation`] when it was asked.
    /// `None` for the answer still allows a wrap.
    pub fn finish(
        &self,
        answer: Option<&str>,
        blind: Option<&str>,
        context: &CursorContext,
        buffer_key: u64,
        version: u64,
    ) -> Option<Fix> {
        let new = answer.map(|answer| rewritten_lines(context, answer, self.echo));
        let fix = |new: Vec<String>, kind, wrapped| Fix {
            buffer_key,
            version,
            start_line: self.start_line,
            old: self.old.clone(),
            new,
            kind,
            wrapped,
        };
        let old_text = self.old.join("\n");
        if self.diagnostic {
            let new = new?;
            let new_text = new.join("\n");
            let fits = new.len() <= self.old.len() + EXTRA_LINES;
            return (fits && new_text != old_text && !new_text.trim().is_empty())
                .then(|| fix(new, FixKind::Diagnostic, false));
        }
        // Typos the blind answer confirms go in first, so the first answer
        // only adds what they leave.
        let mut base = old_text.clone();
        let mut confirmed = 0;
        for (range, word) in self.candidates.iter().rev() {
            if blind.is_some_and(|blind| contains_word(blind, word)) {
                base.replace_range(range.clone(), word);
                confirmed += 1;
            }
        }
        if confirmed > MAX_TYPOS {
            base.clone_from(&old_text);
            confirmed = 0;
        }
        let mut text = base;
        let mut typos = confirmed;
        if let Some((salvaged, found)) =
            new.and_then(|new| salvage(&text, &new.join("\n"), self.nearby.as_deref()))
        {
            text = salvaged;
            typos += found;
        }
        let mut lines = self.old.clone();
        let mut kind = None;
        if text != old_text {
            lines = text.split('\n').map(str::to_string).collect();
            kind = Some(if typos > 0 {
                FixKind::Typo
            } else {
                FixKind::Spacing
            });
        }
        let mut wrapped = false;
        if let (Some((width, indent)), [line]) = (&self.wrap, lines.as_slice())
            && let Some(parts) = wrap_line(line, *width, indent)
        {
            lines = parts;
            wrapped = true;
        }
        let kind = kind.or(wrapped.then_some(FixKind::Wrap))?;
        Some(fix(lines, kind, wrapped))
    }
}

/// Builds the request for a fix to `target`'s lines in `buffer`, the file at
/// `path`, or `None` if there are no lines or too many.
pub fn plan_fix(
    buffer: &TextBuffer,
    path: &str,
    target: &FixTarget,
    limits: &ContextLimits,
) -> Option<(CursorContext, FixPlan)> {
    let line_count = buffer.len_lines();
    let lines = target.lines.start..target.lines.end.min(line_count);
    if lines.is_empty() || lines.len() > MAX_FIX_LINES {
        return None;
    }
    let old: Vec<String> = lines
        .clone()
        .map(|index| full_line(buffer, index, limits.max_line_chars))
        .collect::<Option<_>>()?;
    let line = |index| clipped_line(buffer, index, limits.max_line_chars).to_string();
    let indent: String = old[0]
        .chars()
        .take_while(|c| matches!(c, ' ' | '\t'))
        .collect();
    let before: Vec<String> = (lines.start.saturating_sub(limits.prefix_lines)..lines.start)
        .map(line)
        .collect();
    let after_end = lines
        .end
        .saturating_add(limits.suffix_lines)
        .min(line_count);
    let after: Vec<String> = (lines.end..after_end).map(line).collect();

    let mut input_prefix: String = before.iter().map(|text| format!("{text}\n")).collect();
    let blind_prefix = input_prefix.clone();
    let comment = comment_token(path);
    if let Some(comment) = comment {
        match target.diagnostic.as_deref() {
            Some(message) => {
                let summary = message.lines().next().unwrap_or_default().trim();
                input_prefix.push_str(&format!("{indent}{comment} FIXME: {summary}\n"));
            }
            None if old.len() == 1 => {
                let text = old[0].trim();
                input_prefix.push_str(&format!(
                    "{indent}{comment} Fix typos and spacing: {text}\n"
                ));
            }
            None => {
                input_prefix.push_str(&format!("{indent}{comment} Fix typos and spacing:\n"));
                for text in &old {
                    let text = text
                        .strip_prefix(indent.as_str())
                        .unwrap_or(text.trim_start());
                    input_prefix.push_str(&format!("{indent}{comment} {text}\n"));
                }
            }
        }
    }
    let mut input_suffix: String = after.iter().map(|text| format!("\n{text}")).collect();
    input_suffix.push('\n');
    let next_lines = after.iter().take(ECHO_LINES).cloned().collect();

    let nearby_lines = || before.iter().chain(&after).map(String::as_str);
    let wrap = wrap_floor(path)
        .filter(|_| target.diagnostic.is_none())
        .and_then(|floor| file_width(nearby_lines(), floor))
        .map(|width| {
            (
                width,
                format!("{indent}{}", indent_unit(&indent, nearby_lines())),
            )
        });
    let context = CursorContext {
        input_prefix,
        indent: indent.chars().count(),
        prompt: indent,
        line_suffix: String::new(),
        input_suffix,
        next_lines,
        mode: LineMode::Multi {
            max_lines: lines.len() + EXTRA_LINES,
        },
        loose_spaces: String::new(),
    };
    // Keep line breaks between identifiers. Diagnostics need no vocabulary.
    let nearby =
        (target.diagnostic.is_none() && buffer.len_bytes() <= MAX_VOCABULARY_BYTES).then(|| {
            let mut text = buffer.slice_chars(0, buffer.line_to_char(lines.start));
            let after = buffer.line_full_end_char(lines.end - 1);
            text.extend(buffer.slice_chars_ref(after, buffer.len_chars()).chunks());
            text
        });
    let candidates = nearby
        .as_deref()
        .map_or_else(Vec::new, |text| typo_candidates(&old.join("\n"), text));
    let blind = (!candidates.is_empty()).then(|| CursorContext {
        input_prefix: blind_prefix,
        ..context.clone()
    });
    let echo = comment.filter(|comment| !old[0].trim_start().starts_with(comment));
    let plan = FixPlan {
        path: path.to_string(),
        start_line: lines.start,
        old,
        nearby,
        diagnostic: target.diagnostic.is_some(),
        wrap,
        candidates,
        blind,
        echo,
    };
    Some((context, plan))
}

/// The lines a cleaned answer to a fix request proposes: the answer
/// continues the first line's indent. Comment lines at its start, which echo
/// the note above the gap, are dropped.
fn rewritten_lines(context: &CursorContext, answer: &str, echo: Option<&str>) -> Vec<String> {
    let mut lines: Vec<String> = answer.split('\n').map(str::to_string).collect();
    if let Some(first) = lines.first_mut() {
        first.insert_str(0, &context.prompt);
    }
    if let Some(comment) = echo {
        while lines.len() > 1 && lines[0].trim_start().starts_with(comment) {
            lines.remove(0);
        }
    }
    lines
}

/// The line comment of the file's language, or `None` if Redox doesn't know
/// it.
fn comment_token(path: &str) -> Option<&'static str> {
    let extension = path.rsplit_once('.').map(|(_, extension)| extension)?;
    Some(match extension {
        "rs" | "c" | "h" | "cc" | "cpp" | "hpp" | "cs" | "go" | "java" | "js" | "jsx" | "ts"
        | "tsx" | "kt" | "swift" | "zig" | "dart" | "scala" => "//",
        "py" | "rb" | "sh" | "bash" | "zsh" | "fish" | "toml" | "yaml" | "yml" | "pl" | "r"
        | "ex" | "exs" | "nix" => "#",
        "lua" | "sql" | "hs" => "--",
        _ => return None,
    })
}

/// The narrowest width a long line in this language is broken at, or
/// `None` if its lines are never broken: Go needs a trailing comma before a
/// closing bracket on a line of its own, and TOML keeps inline tables on one
/// line. Rust's floor is rustfmt's width and Python's is Black's.
fn wrap_floor(path: &str) -> Option<usize> {
    let extension = path.rsplit_once('.').map_or("", |(_, extension)| extension);
    match extension {
        "rs" => Some(100),
        "py" => Some(88),
        "c" | "h" | "cc" | "cpp" | "hpp" | "cs" | "java" | "js" | "jsx" | "ts" | "tsx" | "kt"
        | "swift" | "dart" | "scala" | "lua" => Some(80),
        _ => None,
    }
}

/// How many columns `text` takes, a tab as four.
fn columns(text: &str) -> usize {
    text.chars().map(|c| if c == '\t' { 4 } else { 1 }).sum()
}

/// The narrowest standard width of at least `floor` that every line of
/// `lines` fits in, or `None` if some line is wider than any.
fn file_width<'a>(lines: impl Iterator<Item = &'a str>, floor: usize) -> Option<usize> {
    let widest = lines.map(columns).max().unwrap_or(0);
    STANDARD_WIDTHS
        .into_iter()
        .find(|&width| width >= floor && widest <= width)
}

/// One step of indent in this file: a tab after tab-indented lines,
/// otherwise the smallest indent of `lines`, or four spaces.
fn indent_unit<'a>(indent: &str, lines: impl Iterator<Item = &'a str>) -> String {
    if indent.contains('\t') {
        return "\t".to_string();
    }
    let smallest = lines
        .filter(|line| !line.trim().is_empty())
        .map(|line| line.chars().take_while(|&c| c == ' ').count())
        .filter(|&spaces| spaces > 0)
        .min()
        .unwrap_or(4);
    " ".repeat(smallest.clamp(2, 8))
}

/// Breaks `line`, if it is wider than `width`, inside the brackets that hold
/// most of it: the opening bracket ends the first line, the contents go on
/// the next lines with `inner_indent`, one item a line if they don't fit on
/// one, and the closing bracket starts the last. Only whitespace changes.
/// `None` if the line fits, holds a comment, or has no brackets to break in.
fn wrap_line(line: &str, width: usize, inner_indent: &str) -> Option<Vec<String>> {
    if columns(line) <= width {
        return None;
    }
    let spans = spans(line);
    let token = |span: &Range<usize>| &line[span.clone()];
    let comment = spans.windows(2).any(|pair| {
        let (first, second) = (token(&pair[0]), token(&pair[1]));
        first == "/" && second == "/" && pair[0].end == pair[1].start
    }) || spans.iter().any(|span| token(span) == "#");
    if comment {
        return None;
    }
    let mut open = Vec::new();
    let mut pairs = Vec::new();
    for (index, span) in spans.iter().enumerate() {
        match token(span) {
            "(" | "[" | "{" => open.push(index),
            ")" | "]" | "}" => {
                if let Some(start) = open.pop() {
                    pairs.push((start, index));
                }
            }
            _ => {}
        }
    }
    let (start, end) = pairs
        .into_iter()
        .filter(|&(start, end)| end > start + 1 && columns(&line[..spans[start].end]) <= width)
        .max_by_key(|&(start, end)| (spans[end].start - spans[start].end, usize::MAX - start))?;
    let indent: String = line
        .chars()
        .take_while(|c| matches!(c, ' ' | '\t'))
        .collect();
    let inner = &spans[start + 1..end];
    let mut lines = vec![line[..spans[start].end].trim_end().to_string()];
    let all = format!(
        "{inner_indent}{}",
        line[inner[0].start..inner[inner.len() - 1].end].trim()
    );
    if columns(&all) <= width {
        lines.push(all);
    } else {
        // One item a line, split at the commas outside nested brackets.
        let mut depth = 0usize;
        let mut item_start = inner[0].start;
        for (index, span) in inner.iter().enumerate() {
            match token(span) {
                "(" | "[" | "{" => depth += 1,
                ")" | "]" | "}" => depth = depth.saturating_sub(1),
                "," if depth == 0 && index + 1 < inner.len() => {
                    lines.push(format!(
                        "{inner_indent}{}",
                        line[item_start..span.end].trim()
                    ));
                    item_start = inner[index + 1].start;
                }
                _ => {}
            }
        }
        let last = &line[item_start..inner[inner.len() - 1].end];
        lines.push(format!("{inner_indent}{}", last.trim()));
    }
    lines.push(format!("{indent}{}", line[spans[end].start..].trim_end()));
    let glyphs = |text: &str| {
        text.chars()
            .filter(|c| !c.is_whitespace())
            .collect::<String>()
    };
    (glyphs(&lines.join("")) == glyphs(line)).then_some(lines)
}

/// Takes from `new`, the model's rewrite of `old`, the edits that cannot
/// change what `old` does, and applies them to `old`: words a letter or two
/// apart, where both neighbours match and the old word is used nowhere in
/// `nearby`, and the spacing between tokens that sit side by side in both.
/// Returns the result and how many words it changed, or `None` if the two
/// have nothing to align.
fn salvage(old: &str, new: &str, nearby: Option<&str>) -> Option<(String, usize)> {
    let (old_spans, new_spans) = (spans(old), spans(new));
    let (n, m) = (old_spans.len(), new_spans.len());
    if n == 0 || m == 0 || n.saturating_mul(m) > MAX_ALIGN_CELLS {
        return None;
    }
    let old_token = |i: usize| &old[old_spans[i].clone()];
    let new_token = |j: usize| &new[new_spans[j].clone()];
    let same = |i: usize, j: usize| old_token(i) == new_token(j);
    let similar = |i: usize, j: usize| {
        let (was, now) = (old_token(i), new_token(j));
        nearby.is_some()
            && was != now
            && is_word(was)
            && is_word(now)
            && was.chars().count() >= 3
            && was.chars().count().abs_diff(now.chars().count()) <= 2
            && typo_distance(was, now) <= 2
    };
    // cost[i][j]: the fewest edits aligning old[i..] with new[j..].
    let width = m + 1;
    let at = |i: usize, j: usize| i * width + j;
    let mut cost = vec![0u32; (n + 1) * width];
    for i in (0..=n).rev() {
        for j in (0..=m).rev() {
            cost[at(i, j)] = if i == n {
                (m - j) as u32
            } else if j == m {
                (n - i) as u32
            } else {
                let mut best = 1 + cost[at(i + 1, j)].min(cost[at(i, j + 1)]);
                if same(i, j) {
                    best = best.min(cost[at(i + 1, j + 1)]);
                } else if similar(i, j) {
                    best = best.min(1 + cost[at(i + 1, j + 1)]);
                }
                best
            };
        }
    }
    let mut pair: Vec<Option<usize>> = vec![None; n];
    let (mut i, mut j) = (0, 0);
    while i < n && j < m {
        let here = cost[at(i, j)];
        if (same(i, j) && here == cost[at(i + 1, j + 1)])
            || (similar(i, j) && here == 1 + cost[at(i + 1, j + 1)])
        {
            pair[i] = Some(j);
            i += 1;
            j += 1;
        } else if here == 1 + cost[at(i + 1, j)] {
            i += 1;
        } else {
            j += 1;
        }
    }
    let mut typos: Vec<bool> = (0..n)
        .map(|i| {
            pair[i].is_some_and(|j| {
                let left = i == 0 || (j > 0 && pair[i - 1] == Some(j - 1));
                let right = i + 1 == n || pair[i + 1] == Some(j + 1);
                !same(i, j)
                    && left
                    && right
                    && nearby.is_some_and(|text| !contains_word(text, old_token(i)))
            })
        })
        .collect();
    let typo_count = typos.iter().filter(|&&typo| typo).count();
    if typo_count > MAX_TYPOS {
        typos.fill(false);
    }
    let typo_count = typos.iter().filter(|&&typo| typo).count();

    let mut text = old[..old_spans[0].start].to_string();
    for i in 0..n {
        let token = match pair[i] {
            Some(j) if typos[i] => new_token(j),
            _ => old_token(i),
        };
        text.push_str(token);
        let old_end = old_spans.get(i + 1).map_or(old.len(), |span| span.start);
        let old_gap = &old[old_spans[i].end..old_end];
        let new_gap = match (pair[i], pair.get(i + 1)) {
            (Some(j), Some(&Some(k))) if k == j + 1 => {
                Some(&new[new_spans[j].end..new_spans[k].start])
            }
            (Some(j), None) if j + 1 == m => Some(&new[new_spans[j].end..]),
            _ => None,
        };
        let before = token.chars().next_back().unwrap_or(' ');
        let after = old_spans
            .get(i + 1)
            .and_then(|span| old[span.clone()].chars().next());
        let gap = new_gap
            .filter(|new_gap| spacing_allowed(before, after, old_gap, new_gap))
            .unwrap_or(old_gap);
        text.push_str(gap);
    }
    Some((text, typo_count))
}

/// The words of `text` used nowhere in `nearby`, each with the one word of
/// `nearby` it is a letter or two from, if there is exactly one.
fn typo_candidates(text: &str, nearby: &str) -> Vec<(Range<usize>, String)> {
    let vocabulary: HashSet<&str> = nearby
        .split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .filter(|word| word.len() >= 4)
        .collect();
    let spans = spans(text);
    let first_word = spans
        .iter()
        .map(|span| &text[span.clone()])
        .find(|token| is_word(token));
    if first_word.is_some_and(|word| IMPORTING.contains(&word)) {
        return Vec::new();
    }
    let mut candidates = Vec::new();
    for (index, span) in spans.iter().enumerate() {
        let word = &text[span.clone()];
        let declared = index > 0 && DECLARING.contains(&&text[spans[index - 1].clone()]);
        if !is_word(word)
            || word.chars().count() < 4
            || declared
            || KEYWORDS.contains(&word)
            || vocabulary.contains(word)
        {
            continue;
        }
        if let Some(known) = closest_word(word, &vocabulary) {
            candidates.push((span.clone(), known.to_string()));
        }
    }
    candidates
}

/// The one word of `vocabulary` that `word` looks like a typo for: the same
/// first letter, one edit away (two for words of six letters or more), and
/// not just another form of it, such as a plural, a capitalised form or
/// another number. `None` if no word, or more than one, is that close.
fn closest_word<'a>(word: &str, vocabulary: &HashSet<&'a str>) -> Option<&'a str> {
    let length = word.chars().count();
    let limit = if length <= 5 { 1 } else { 2 };
    let first = word.chars().next();
    let digitless = |text: &str| -> String {
        let digit = |c: &char| c.is_ascii_digit();
        text.chars().filter(|c| !digit(c)).collect()
    };
    let mut best: Option<(usize, &str)> = None;
    let mut tied = false;
    for &candidate in vocabulary {
        if candidate.chars().next() != first
            || candidate.chars().count().abs_diff(length) > 1
            || candidate.starts_with(word)
            || word.starts_with(candidate)
            || candidate.eq_ignore_ascii_case(word)
            || digitless(candidate) == digitless(word)
        {
            continue;
        }
        let distance = typo_distance(word, candidate);
        if distance > limit {
            continue;
        }
        match best {
            Some((closest, _)) if distance > closest => {}
            Some((closest, _)) if distance == closest => tied = true,
            _ => {
                best = Some((distance, candidate));
                tied = false;
            }
        }
    }
    best.filter(|_| !tied).map(|(_, candidate)| candidate)
}

/// Whether the whitespace between `before` and `after` (`None` at the end)
/// may change from `old_gap` to `new_gap` without changing the code: line
/// breaks stay where they are, words keep their separation, and operators
/// that were apart stay apart, so `- -x` never becomes `--x`.
fn spacing_allowed(before: char, after: Option<char>, old_gap: &str, new_gap: &str) -> bool {
    if old_gap.contains('\n') || new_gap.contains('\n') {
        return old_gap == new_gap;
    }
    let Some(after) = after else {
        return true;
    };
    let wordy = |c: char| c.is_alphanumeric() || c == '_';
    // Commas, semicolons and brackets join nothing into an operator.
    let separator = |c: char| matches!(c, ',' | ';' | '(' | ')' | '[' | ']' | '{' | '}');
    if wordy(before) && wordy(after) {
        old_gap.is_empty() == new_gap.is_empty()
    } else if !wordy(before) && !wordy(after) {
        !new_gap.is_empty() || old_gap.is_empty() || separator(before) || separator(after)
    } else {
        true
    }
}

/// The tokens of `text`, as byte ranges: words; string and character
/// literals, to the closing quote or the end of the line, so their insides
/// are never respaced; and any other character but whitespace on its own.
fn spans(text: &str) -> Vec<Range<usize>> {
    let wordy = |c: char| c.is_alphanumeric() || c == '_';
    let mut spans = Vec::new();
    let mut chars = text.char_indices().peekable();
    while let Some((start, c)) = chars.next() {
        if c.is_whitespace() {
            continue;
        }
        let mut end = start + c.len_utf8();
        if wordy(c) {
            while let Some(&(index, next)) = chars.peek() {
                if !wordy(next) {
                    break;
                }
                end = index + next.len_utf8();
                chars.next();
            }
        } else if matches!(c, '"' | '\'' | '`') {
            let mut escaped = false;
            while let Some(&(index, next)) = chars.peek() {
                if next == '\n' {
                    break;
                }
                end = index + next.len_utf8();
                chars.next();
                if escaped {
                    escaped = false;
                } else if next == '\\' {
                    escaped = true;
                } else if next == c {
                    break;
                }
            }
        }
        spans.push(start..end);
    }
    spans
}

fn is_word(token: &str) -> bool {
    token.chars().all(|c| c.is_alphanumeric() || c == '_')
}

/// Whether `word` appears in `text` as a whole word.
fn contains_word(text: &str, word: &str) -> bool {
    text.split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .any(|token| token == word)
}

/// Edits between `a` and `b`, where swapping two neighbouring letters counts
/// as one, as typing them in the wrong order does.
fn typo_distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let width = b.len() + 1;
    let mut table: Vec<usize> = vec![0; (a.len() + 1) * width];
    for i in 0..=a.len() {
        for j in 0..=b.len() {
            table[i * width + j] = if i == 0 || j == 0 {
                i + j
            } else {
                let substitute = table[(i - 1) * width + j - 1] + usize::from(a[i - 1] != b[j - 1]);
                let mut best = substitute
                    .min(table[(i - 1) * width + j] + 1)
                    .min(table[i * width + j - 1] + 1);
                if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                    best = best.min(table[(i - 2) * width + j - 2] + 1);
                }
                best
            };
        }
    }
    table[a.len() * width + b.len()]
}

/// Marks the characters of `old` not kept in `new`, and those of `new` not
/// taken from `old`, along a longest common subsequence.
fn char_changes(old: &[char], new: &[char]) -> (Vec<bool>, Vec<bool>) {
    let (n, m) = (old.len(), new.len());
    // Highlight the full replacement if a fine-grained diff is too costly.
    if n.saturating_mul(m) > MAX_ALIGN_CELLS {
        return (vec![true; n], vec![true; m]);
    }
    let mut lengths = vec![0u32; (n + 1) * (m + 1)];
    let at = |i: usize, j: usize| i * (m + 1) + j;
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            lengths[at(i, j)] = if old[i] == new[j] {
                lengths[at(i + 1, j + 1)] + 1
            } else {
                lengths[at(i + 1, j)].max(lengths[at(i, j + 1)])
            };
        }
    }
    let (mut removed, mut added) = (vec![true; n], vec![true; m]);
    let (mut i, mut j) = (0, 0);
    while i < n && j < m {
        if old[i] == new[j] {
            removed[i] = false;
            added[j] = false;
            i += 1;
            j += 1;
        } else if lengths[at(i + 1, j)] >= lengths[at(i, j + 1)] {
            i += 1;
        } else {
            j += 1;
        }
    }
    (removed, added)
}

/// Splits per-character flags for `text` at its newlines, dropping the
/// newlines' own flags.
fn split_lines(text: &[char], flags: &[bool]) -> Vec<Vec<bool>> {
    let mut lines = vec![Vec::new()];
    for (&c, &flag) in text.iter().zip(flags) {
        if c == '\n' {
            lines.push(Vec::new());
        } else if let Some(line) = lines.last_mut() {
            line.push(flag);
        }
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `text` with every typo candidate taken.
    fn nearby_typos(text: &str, nearby: &str) -> Option<String> {
        let candidates = typo_candidates(text, nearby);
        let mut fixed = text.to_string();
        for (range, word) in candidates.iter().rev() {
            fixed.replace_range(range.clone(), word);
        }
        (!candidates.is_empty()).then_some(fixed)
    }

    fn salvaged(old: &str, new: &str, nearby: &str) -> Option<(String, usize)> {
        salvage(old, new, Some(nearby)).filter(|(text, _)| text != old)
    }

    #[test]
    fn a_misspelt_word_is_taken_from_a_rewrite_that_tidies_more() {
        assert_eq!(
            salvaged(
                "        (dx * dx + dy * dy).sqtr()",
                "        return (dx * dx + dy * dy).sqrt();",
                "let dx = 1.0;"
            ),
            Some(("        (dx * dx + dy * dy).sqrt()".to_string(), 1))
        );
        assert_eq!(
            salvaged("retrun total;", "return total;", "let total = 0;"),
            Some(("return total;".to_string(), 1))
        );
        assert_eq!(
            salvaged("self.count += 1;", "self.counts += 1;", "count: usize,"),
            None,
            "count is used nearby, so it is no typo"
        );
        assert_eq!(salvaged("let x = width;", "let x = height;", ""), None);
        assert_eq!(salvaged("let x = a + b;", "let x = a - b;", ""), None);
        assert_eq!(
            salvaged(
                "let q = Point::new(4,6);",
                "let q = Point { x: 4, y: 6 };",
                ""
            ),
            None,
            "a different way of writing it gives nothing"
        );
    }

    #[test]
    fn spacing_is_taken_only_where_it_cannot_change_the_code() {
        assert_eq!(
            salvaged("let q = Point::new(4,6)", "let q = Point::new(4, 6);", ""),
            Some(("let q = Point::new(4, 6)".to_string(), 0)),
            "the added semicolon is left out"
        );
        assert_eq!(
            salvaged("let x = 1;", "letx = 1;", ""),
            None,
            "joins two words"
        );
        assert_eq!(
            salvaged("letx = 1;", "let x = 1;", ""),
            None,
            "splits a word"
        );
        assert_eq!(
            salvaged("let y = - -x;", "let y = --x;", ""),
            None,
            "joins two operators"
        );
        assert_eq!(
            salvaged("let y =-x;", "let y = -x;", ""),
            Some(("let y = -x;".to_string(), 0))
        );
        assert_eq!(
            salvaged("run(go(x) ) ;", "run(go(x));", ""),
            Some(("run(go(x));".to_string(), 0))
        );
        assert_eq!(
            salvaged(r#"say("a  b");"#, r#"say("a b");"#, ""),
            None,
            "the inside of a string stays"
        );
        assert_eq!(
            salvaged("a(\n  b)", "a(b)", ""),
            None,
            "line breaks stay where they are"
        );
        assert_eq!(salvaged("foo();", "foo();", ""), None);
    }

    #[test]
    fn a_word_a_letter_from_one_used_nearby_is_a_typo() {
        let nearby = "let state = make();\nlet height = 4;\nitems.push(x);\nlet count = 0;";
        assert_eq!(
            nearby_typos("let cursor_line = satte", nearby).as_deref(),
            Some("let cursor_line = state")
        );
        assert_eq!(
            nearby_typos("    total += heihgt; items.psuh(y);", nearby).as_deref(),
            Some("    total += height; items.push(y);")
        );
        assert_eq!(nearby_typos("let x = counts;", nearby), None, "a plural");
        assert_eq!(nearby_typos("let x = State;", nearby), None, "another case");
        assert_eq!(nearby_typos("let satte = 1;", nearby), None, "a new name");
        assert_eq!(
            nearby_typos("filter(move |x| x)", "let mode = 1;"),
            None,
            "a keyword"
        );
        assert_eq!(
            nearby_typos(
                "use crate::style::UndoTreeStyle;",
                "let s = UndoTreeState::new();"
            ),
            None,
            "an import"
        );
        assert_eq!(
            nearby_typos(r#"say("satte");"#, nearby),
            None,
            "inside a string"
        );
        assert_eq!(
            nearby_typos("let x = line2;", "let line1 = 0;"),
            None,
            "another number"
        );
        assert_eq!(
            nearby_typos("let x = sate;", "let save = 0; let same = 1;"),
            None,
            "two words as close"
        );
        assert_eq!(typo_distance("psuh", "push"), 1);
        assert_eq!(typo_distance("kitten", "sitting"), 3);
    }

    #[test]
    fn a_typo_only_the_file_suggests_needs_the_blind_answer_to_agree() {
        let text = "fn main() {\n    let state = make();\n    show(satte);\n}\n";
        let (context, plan) = planned(text, "src/main.rs", 2, None);
        let blind = plan.confirmation().expect("a candidate to confirm");
        assert_eq!(blind.input_prefix, "fn main() {\n    let state = make();\n");
        assert_eq!(blind.input_suffix, context.input_suffix);
        // The first answer copies the typo, as small models do.
        let copied = Some("show(satte);");
        let fix = plan
            .finish(copied, Some("show(state);"), &context, 1, 1)
            .unwrap();
        assert_eq!(fix.new, ["    show(state);"]);
        assert_eq!(fix.kind, FixKind::Typo);
        assert_eq!(
            plan.finish(copied, Some("draw(other);"), &context, 1, 1),
            None,
            "the blind answer doesn't agree"
        );
        let (_, plain) = planned(text, "src/main.rs", 1, None);
        assert!(plain.confirmation().is_none(), "nothing to confirm");
    }

    #[test]
    fn a_joined_word_is_never_taken_as_a_typo() {
        // Aligning `let` with `letx` leaves `x` unmatched beside it.
        assert_eq!(salvaged("let x = 1;", "letx = 1;", ""), None);
        assert_eq!(salvaged("foo bar baz", "foobar baz", ""), None);
    }

    fn planned(
        text: &str,
        path: &str,
        line: usize,
        diagnostic: Option<&str>,
    ) -> (CursorContext, FixPlan) {
        let buffer = TextBuffer::from_text(text);
        let target = FixTarget {
            lines: line..line + 1,
            diagnostic: diagnostic.map(str::to_string),
        };
        plan_fix(&buffer, path, &target, &ContextLimits::default()).unwrap()
    }

    #[test]
    fn a_fix_cannot_replace_a_line_it_only_saw_in_part() {
        let limits = ContextLimits {
            max_line_chars: 4,
            ..ContextLimits::default()
        };
        let buffer = TextBuffer::from_text("éabc\r\nlonger\n");
        for diagnostic in [None, Some("typo".into())] {
            let mut target = FixTarget {
                lines: 0..1,
                diagnostic,
            };
            let (context, plan) = plan_fix(&buffer, "a.rs", &target, &limits).unwrap();
            assert_eq!(plan.old, ["éabc"]);
            assert!(context.input_suffix.starts_with("\nlong\n"));
            target.lines = 0..2;
            assert!(plan_fix(&buffer, "a.rs", &target, &limits).is_none());
        }
    }

    #[test]
    fn large_files_allow_spacing_but_skip_unverified_typos() {
        let text = format!("retrun f(a,b);\n{}", "x".repeat(MAX_VOCABULARY_BYTES));
        let (ctx, plan) = planned(&text, "a.rs", 0, None);
        assert!(plan.nearby.is_none());
        let fix = plan
            .finish(Some("return f(a, b);"), None, &ctx, 0, 0)
            .unwrap();
        assert_eq!(fix.new, ["retrun f(a, b);"]);
    }

    #[test]
    fn line_boundaries_do_not_merge_words_in_the_typo_check() {
        let (_, plan) = planned("state\nother\nshow(satte);", "a.rs", 2, None);
        assert!(plan.confirmation().is_some());
    }

    #[test]
    fn the_request_shows_the_old_line_or_the_diagnostic_above_the_gap() {
        let text = "fn main() {\n    let x = 1;\n    retrun x;\n}\n";
        let (context, plan) = planned(text, "src/main.rs", 2, None);
        assert_eq!(
            context.input_prefix,
            "fn main() {\n    let x = 1;\n    // Fix typos and spacing: retrun x;\n"
        );
        assert_eq!(context.prompt, "    ");
        assert_eq!(context.input_suffix, "\n}\n\n");
        assert_eq!(context.next_lines, ["}", ""]);
        assert_eq!(context.mode, LineMode::Multi { max_lines: 3 });
        assert_eq!(plan.old, ["    retrun x;"]);
        assert!(
            !plan.nearby.as_ref().unwrap().contains("retrun"),
            "the old line is not nearby code"
        );

        let (context, _) = planned(
            text,
            "src/main.rs",
            2,
            Some("cannot find value `retrun`\nmore"),
        );
        assert!(
            context
                .input_prefix
                .ends_with("    // FIXME: cannot find value `retrun`\n")
        );
        let (context, _) = planned(text, "notes.md", 2, None);
        assert_eq!(context.input_prefix, "fn main() {\n    let x = 1;\n");

        let long = TextBuffer::from_text(&"x;\n".repeat(30));
        let too_many = FixTarget {
            lines: 0..20,
            diagnostic: None,
        };
        assert!(plan_fix(&long, "a.rs", &too_many, &ContextLimits::default()).is_none());
    }

    #[test]
    fn a_plan_turns_answers_into_fixes() {
        let text = "fn main() {\n    let total = 1;\n    retrun total;\n}\n";
        let (context, plan) = planned(text, "src/main.rs", 2, None);
        let fix = plan
            .finish(Some("return total"), None, &context, 1, 2)
            .unwrap();
        assert_eq!(fix.new, ["    return total;"]);
        assert_eq!(
            (fix.kind, fix.label().as_str()),
            (FixKind::Typo, "fix typo")
        );
        assert_eq!(
            plan.finish(Some("retrun total;"), None, &context, 1, 2),
            None
        );
        assert_eq!(plan.finish(None, None, &context, 1, 2), None);
        let echoed = "// Fix typos and spacing: retrun total;\n    return total;";
        let fix = plan.finish(Some(echoed), None, &context, 1, 2).unwrap();
        assert_eq!(fix.new, ["    return total;"], "the echoed note is dropped");

        let (context, plan) = planned(text, "src/main.rs", 1, Some("expected `u32`"));
        let fix = plan
            .finish(Some("let total: u32 = 1;"), None, &context, 1, 2)
            .unwrap();
        assert_eq!(fix.new, ["    let total: u32 = 1;"]);
        assert_eq!(fix.kind, FixKind::Diagnostic);
        assert_eq!(
            plan.finish(Some("a;\nb;\nc;\nd;"), None, &context, 1, 2),
            None,
            "too many new lines"
        );
    }

    #[test]
    fn a_line_wider_than_the_file_keeps_to_breaks_in_its_brackets() {
        let call = "    let summary = format_summary(total(items), mean(items), items.len());";
        let fits = format!("fn report() {{\n{call}\n}}\n");
        assert_eq!(
            planned(&fits, "a.ts", 1, None).1.wrap,
            Some((80, "        ".to_string()))
        );
        assert_eq!(
            planned(&fits, "a.rs", 1, None)
                .1
                .wrap
                .map(|(width, _)| width),
            Some(100),
            "rustfmt's width for Rust"
        );
        let (context, plan_long) = planned(&fits, "a.ts", 1, None);
        assert_eq!(
            plan_long.finish(None, None, &context, 1, 1),
            None,
            "it fits in 80"
        );

        let wide =
            "    let summary = format_summary_line(total(items), mean(items), items.len(), first);";
        let text = format!("fn report() {{\n{wide}\n}}\n");
        let (context, plan) = planned(&text, "a.ts", 1, None);
        let fix = plan.finish(None, None, &context, 1, 1).unwrap();
        assert_eq!(
            fix.new,
            [
                "    let summary = format_summary_line(",
                "        total(items), mean(items), items.len(), first",
                "    );",
            ]
        );
        assert_eq!(fix.kind, FixKind::Wrap);
        assert_eq!(plan_fix_go(&text), None, "Go is never wrapped");

        let lines = wrap_line(
            "    call(first_argument_value, second_argument_value, third_argument_value, x);",
            40,
            "        ",
        )
        .unwrap();
        assert_eq!(
            lines,
            [
                "    call(",
                "        first_argument_value,",
                "        second_argument_value,",
                "        third_argument_value,",
                "        x",
                "    );",
            ]
        );
        assert_eq!(wrap_line("    short(x);", 80, "        "), None);
        assert_eq!(
            wrap_line(
                "    call(first, second); // a note that runs past the edge",
                30,
                "  "
            ),
            None,
            "a comment is never wrapped"
        );
        assert_eq!(file_width(["x".repeat(130).as_str()].into_iter(), 80), None);
        assert_eq!(
            file_width(["short"].into_iter(), 100),
            Some(100),
            "never under the floor"
        );
    }

    fn plan_fix_go(text: &str) -> Option<(usize, String)> {
        planned(text, "main.go", 1, None).1.wrap
    }

    #[test]
    fn a_typo_fix_can_wrap_too() {
        let wide =
            "    let summary = format_summery_line(total(items), mean(items), items.len(), first);";
        let text = format!("fn report() {{\n{wide}\n}}\n");
        let (context, plan) = planned(&text, "a.ts", 1, None);
        let answer =
            "let summary = format_summary_line(total(items), mean(items), items.len(), first);";
        let fix = plan.finish(Some(answer), None, &context, 1, 1).unwrap();
        assert_eq!(fix.new[0], "    let summary = format_summary_line(");
        assert_eq!(fix.label(), "fix typo, wrap line");
    }

    #[test]
    fn a_large_rewrite_highlights_the_whole_change() {
        let text = vec!['x'; 1025];
        let (removed, added) = char_changes(&text, &vec!['y'; 1025]);
        assert_eq!(removed, vec![true; 1025]);
        assert_eq!(added, removed);
    }

    #[test]
    fn changes_mark_the_characters_each_side_differs_in() {
        let fix = Fix {
            buffer_key: 1,
            version: 1,
            start_line: 0,
            old: vec!["foo(a,b);".to_string()],
            new: vec!["foo(a, b);".to_string()],
            kind: FixKind::Spacing,
            wrapped: false,
        };
        let (removed, added) = fix.changes();
        assert!(removed[0].iter().all(|flag| !flag));
        let added_at: Vec<usize> = added[0]
            .iter()
            .enumerate()
            .filter(|(_, flag)| **flag)
            .map(|(index, _)| index)
            .collect();
        assert_eq!(added_at, [6]);
        assert!(fix.covers(0) && !fix.covers(1));
    }
}
