//! Tree-sitter-backed syntax highlighting for the editor viewport.

use crate::ui::text_style::TextStyle;

use crate::ui::render::LineViewport;
mod indent_parser;
mod languages;

use std::collections::{BTreeMap, VecDeque};
use std::path::Path;

use minui::{Style, TabPolicy, Window, cell_width};
use redox_core::{Pos, Selection, TextBuffer, TextDiff};
use tree_sitter::{
    InputEdit, Node, Parser, Point, Query, QueryCursor, Range, StreamingIterator, Tree,
};
use unicode_segmentation::UnicodeSegmentation;

pub(crate) use self::indent_parser::IndentParser;
use self::indent_parser::string_edit;
use self::languages::{
    LanguageConfig, language_config_for, language_for_path as config_language_for_path,
};
use super::style::{SyntaxRole, UiStyle};
use crate::SOFT_TAB_WIDTH;
use crate::todo::{TodoMatch, find_todo};
use crate::ui::helpers::apply_color_column;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SyntaxLanguage {
    C,
    Cpp,
    Css,
    Go,
    Html,
    JavaScript,
    Json,
    Lua,
    Markdown,
    Python,
    Rust,
    Swift,
    Toml,
    TypeScript,
    Tsx,
    Yaml,
    Zig,
}

/// Todo badges outrank every capture, including those inside doc comments.
const TODO_PRIORITY: u16 = 200;

/// A badge's hidden colon sits on top of the badge itself.
fn todo_priority(role: SyntaxRole) -> u16 {
    TODO_PRIORITY + u16::from(matches!(role, SyntaxRole::TodoColon(_)))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LineSyntaxSpan {
    pub start_byte: usize,
    pub end_byte: usize,
    pub role: SyntaxRole,
    priority: u16,
}

#[derive(Default)]
pub struct SyntaxHighlighter {
    cache: Option<HighlightCache>,
    cache_stale: bool,
    active_scope_cache: Option<ActiveScopeCache>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SyntaxScopePair {
    pub start: Pos,
    pub end: Pos,
}

/// One selected construct, shared by syntax focus and structural overlays.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SyntaxScope {
    /// Header through closing line, with an exclusive end.
    pub extent: SyntaxScopePair,
    /// Delimiter endpoints when present; otherwise the construct's extent.
    pub body: SyntaxScopePair,
}

impl SyntaxScope {
    pub fn lines(self) -> std::ops::Range<usize> {
        self.extent.start.line..self.extent.end.line
    }
}

#[derive(Debug, Clone, Copy)]
struct ActiveScopeCache {
    language: SyntaxLanguage,
    analysis_version: u64,
    cursor_char: usize,
    scope: Option<SyntaxScope>,
}

#[derive(Debug, Clone, Copy)]
pub struct VisibleLineSyntaxSpans<'a> {
    line_spans: &'a [Vec<LineSyntaxSpan>],
    first_line: usize,
    line_count: usize,
}

struct QuerySyntaxEngine {
    language: SyntaxLanguage,
    parser: Parser,
    query: Query,
    capture_roles: Vec<Option<SyntaxCapture>>,
    refine_role: fn(SyntaxRole, &str) -> SyntaxRole,
    inline: Option<InlineSyntaxEngine>,
}

struct InlineSyntaxEngine {
    parser: Parser,
    query: Query,
    capture_roles: Vec<Option<SyntaxCapture>>,
}

impl std::fmt::Debug for SyntaxHighlighter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SyntaxHighlighter")
            .field("cache", &self.cache)
            .finish()
    }
}

#[derive(Debug)]
pub(crate) struct HighlightCache {
    language: SyntaxLanguage,
    line_spans: Vec<Vec<LineSyntaxSpan>>,
    tree: Tree,
    source: TextBuffer,
}

impl HighlightCache {
    fn rebase(&mut self, buffer: &TextBuffer) {
        let Some(change) = TextDiff::between(&self.source, buffer) else {
            return;
        };
        let first_line = self.source.char_to_line(change.start_char);
        let old_end_line = self
            .source
            .char_to_line(change.start_char + change.deleted.chars().count());
        let new_end_line = buffer.char_to_line(change.start_char + change.inserted.chars().count());
        let region_start = self
            .source
            .char_to_byte(self.source.line_to_char(first_line));
        let edit_start = self.source.char_to_byte(change.start_char) - region_start;
        let old_end = edit_start + change.deleted.len();
        let new_end = edit_start + change.inserted.len();
        let source = buffer.slice_chars(
            buffer.line_to_char(first_line),
            buffer.line_char_range(new_end_line).end,
        );
        let line_starts = compute_line_start_bytes(&source);
        let mut replacement = vec![Vec::new(); new_end_line - first_line + 1];

        // Preserve spans crossing the edit and shift the untouched suffix.
        for line in first_line..=old_end_line {
            let line_start =
                self.source.char_to_byte(self.source.line_to_char(line)) - region_start;
            for span in &self.line_spans[line] {
                let start = line_start + span.start_byte;
                let end = line_start + span.end_byte;
                if start >= edit_start && end <= old_end && old_end > edit_start {
                    continue;
                }
                let start_byte = if start >= old_end {
                    new_end + (start - old_end)
                } else {
                    start.min(edit_start)
                };
                let end_byte = if end >= old_end {
                    new_end + (end - old_end)
                } else if end > edit_start {
                    new_end
                } else {
                    end
                };
                push_token_to_lines(
                    TokenSpan {
                        start_byte,
                        end_byte,
                        role: span.role,
                        priority: span.priority,
                    },
                    &line_starts,
                    source.len(),
                    &mut replacement,
                );
            }
        }

        // A block move or indentation change can replace several whole lines.
        // Recover their existing colours by content, including block context.
        if old_end_line > first_line || new_end_line > first_line {
            let mut previous_lines = BTreeMap::new();
            for line in first_line..=old_end_line {
                let text = self.source.line_string(line);
                let content = text.trim_start_matches([' ', '\t']);
                if !content.is_empty() {
                    previous_lines
                        .entry(content.to_owned())
                        .or_insert_with(VecDeque::new)
                        .push_back((line, text.len() - content.len()));
                }
            }
            for (offset, spans) in replacement.iter_mut().enumerate() {
                let text = buffer.line_string(first_line + offset);
                let content = text.trim_start_matches([' ', '\t']);
                if let Some((line, old_indent)) = previous_lines
                    .get_mut(content)
                    .and_then(VecDeque::pop_front)
                {
                    let new_indent = text.len() - content.len();
                    *spans = self.line_spans[line]
                        .iter()
                        .map(|span| LineSyntaxSpan {
                            start_byte: span.start_byte.saturating_sub(old_indent) + new_indent,
                            end_byte: span.end_byte.saturating_sub(old_indent) + new_indent,
                            ..*span
                        })
                        .filter(|span| span.start_byte < span.end_byte)
                        .collect();
                }
            }
        }
        for spans in &mut replacement {
            spans.sort_by_key(|span| (span.start_byte, span.end_byte, span.priority));
        }
        self.line_spans
            .splice(first_line..=old_end_line, replacement);
        self.tree.edit(&tree_edit(&self.source, buffer, &change));
        self.source = buffer.clone();
    }
}

fn tree_edit(before: &TextBuffer, after: &TextBuffer, change: &TextDiff) -> InputEdit {
    let point = |source: &TextBuffer, character: usize| {
        let row = source.char_to_line(character);
        Point::new(
            row,
            source.char_to_byte(character) - source.char_to_byte(source.line_to_char(row)),
        )
    };
    let start_byte = before.char_to_byte(change.start_char);
    InputEdit {
        start_byte,
        old_end_byte: start_byte + change.deleted.len(),
        new_end_byte: start_byte + change.inserted.len(),
        start_position: point(before, change.start_char),
        old_end_position: point(before, change.start_char + change.deleted.chars().count()),
        new_end_position: point(after, change.start_char + change.inserted.chars().count()),
    }
}

/// Worker-owned parser and queries. Retain only the most recently parsed document.
#[derive(Default)]
pub(crate) struct SyntaxParser {
    engine: Option<QuerySyntaxEngine>,
    previous: Option<(TextBuffer, Tree)>,
}

impl std::fmt::Debug for SyntaxParser {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SyntaxParser").finish_non_exhaustive()
    }
}

impl SyntaxParser {
    pub(crate) fn compute_cache(
        &mut self,
        buffer: &TextBuffer,
        language: SyntaxLanguage,
    ) -> Option<HighlightCache> {
        if self
            .engine
            .as_ref()
            .is_none_or(|engine| engine.language != language)
        {
            self.previous = None;
            self.engine = QuerySyntaxEngine::new(language_config_for(language)?);
        }
        let engine = self.engine.as_mut()?;
        let mut previous_parse = self.previous.take();
        if let Some((previous, tree)) = &mut previous_parse
            && let Some(change) = TextDiff::between(previous, buffer)
        {
            tree.edit(&tree_edit(previous, buffer, &change));
        }
        let source = buffer.to_string();
        let (line_spans, tree) =
            engine.parse_line_spans(&source, previous_parse.as_ref().map(|(_, tree)| tree))?;
        self.previous = Some((buffer.clone(), tree.clone()));
        Some(HighlightCache {
            language,
            line_spans,
            tree,
            source: buffer.clone(),
        })
    }
}

#[derive(Debug, Clone, Copy)]
struct TokenSpan {
    start_byte: usize,
    end_byte: usize,
    role: SyntaxRole,
    priority: u16,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct SyntaxCapture {
    pub(crate) role: SyntaxRole,
    pub(crate) priority: u16,
}

/// Language-agnostic syntax highlighting engine with Tree-sitter.
impl QuerySyntaxEngine {
    fn new(config: &'static LanguageConfig) -> Option<Self> {
        let mut parser = Parser::new();
        let language = (config.grammar)();
        if parser.set_language(&language).is_err() {
            return None;
        }
        let query_source = config.highlights_queries.join("\n");
        let query = Query::new(&language, &query_source).ok()?;
        let capture_roles = query
            .capture_names()
            .iter()
            .map(|capture| (config.capture_mapping)(capture))
            .collect();

        let inline = config.inline_grammar.and_then(|grammar| {
            let mut parser = Parser::new();
            let language = grammar();
            if parser.set_language(&language).is_err() {
                return None;
            }
            let query_source = config.inline_highlights_queries.join("\n");
            let query = Query::new(&language, &query_source).ok()?;
            let capture_roles = query
                .capture_names()
                .iter()
                .map(|capture| (config.capture_mapping)(capture))
                .collect();

            Some(InlineSyntaxEngine {
                parser,
                query,
                capture_roles,
            })
        });

        Some(Self {
            language: config.language,
            parser,
            query,
            capture_roles,
            refine_role: config.refine_role,
            inline,
        })
    }

    fn parse_line_spans(
        &mut self,
        source: &str,
        previous_tree: Option<&Tree>,
    ) -> Option<(Vec<Vec<LineSyntaxSpan>>, Tree)> {
        let line_starts = compute_line_start_bytes(source);
        let mut line_spans: Vec<Vec<LineSyntaxSpan>> = vec![Vec::new(); line_starts.len().max(1)];

        let tree = self.parser.parse(source, previous_tree)?;

        let mut tokens = Vec::new();
        collect_query_tokens(
            &self.query,
            &self.capture_roles,
            self.refine_role,
            tree.root_node(),
            source,
            &mut tokens,
        );
        if let Some(inline) = &mut self.inline {
            inline.parse_tokens(source, tree.root_node(), self.refine_role, &mut tokens);
        }
        if self.language == SyntaxLanguage::Markdown {
            collect_markdown_highlight_tokens(source, &line_starts, &mut tokens);
        }
        collect_todo_tokens(source, &mut tokens);

        for token in tokens {
            push_token_to_lines(token, &line_starts, source.len(), line_spans.as_mut_slice());
        }

        for spans in &mut line_spans {
            spans.sort_by_key(|span| (span.start_byte, span.end_byte, span.priority));
        }

        Some((line_spans, tree))
    }
}

impl InlineSyntaxEngine {
    fn parse_tokens(
        &mut self,
        source: &str,
        root: Node<'_>,
        refine_role: fn(SyntaxRole, &str) -> SyntaxRole,
        tokens: &mut Vec<TokenSpan>,
    ) {
        let mut ranges = Vec::new();
        collect_inline_ranges(root, &mut ranges);
        for range in ranges {
            if self.parser.set_included_ranges(&[range]).is_err() {
                continue;
            }
            let Some(tree) = self.parser.parse(source, None) else {
                continue;
            };
            collect_query_tokens(
                &self.query,
                &self.capture_roles,
                refine_role,
                tree.root_node(),
                source,
                tokens,
            );
        }
    }
}

fn collect_query_tokens(
    query: &Query,
    capture_roles: &[Option<SyntaxCapture>],
    refine_role: fn(SyntaxRole, &str) -> SyntaxRole,
    node: Node<'_>,
    source: &str,
    tokens: &mut Vec<TokenSpan>,
) {
    let mut query_cursor = QueryCursor::new();
    let mut captures = query_cursor.captures(query, node, source.as_bytes());
    while {
        captures.advance();
        captures.get().is_some()
    } {
        let (query_match, capture_index) = captures
            .get()
            .expect("query capture should exist after advance");
        let capture = query_match.captures()[*capture_index];
        let Some(syntax_capture) = capture_roles.get(capture.index as usize).copied().flatten()
        else {
            continue;
        };

        let role = refine_role(syntax_capture.role, capture.node.kind());
        tokens.push(TokenSpan {
            start_byte: capture.node.start_byte(),
            end_byte: capture.node.end_byte(),
            role,
            priority: syntax_capture.priority,
        });
    }
}

/// Spans covering a todo comment's badge and its message within `line`.
pub(crate) fn todo_spans_in_line(
    line: &str,
    todo: &TodoMatch,
) -> [(std::ops::Range<usize>, SyntaxRole); 3] {
    // The badge takes the space before the keyword, and its colon is drawn in the fill
    // colour, so `TODO:` reads as a ` TODO ` pill.
    let start = todo.keyword.start - usize::from(line[..todo.keyword.start].ends_with([' ', '\t']));
    let colon = todo.keyword.end - 1;
    [
        (start..todo.keyword.end, SyntaxRole::Todo(todo.kind)),
        (colon..todo.keyword.end, SyntaxRole::TodoColon(todo.kind)),
        (todo.message.clone(), SyntaxRole::TodoMessage(todo.kind)),
    ]
}

/// Adds badge and message tokens for todo keywords inside comment tokens.
fn collect_todo_tokens(source: &str, tokens: &mut Vec<TokenSpan>) {
    let mut seen = std::collections::HashSet::new();
    let mut todos = Vec::new();
    for token in tokens
        .iter()
        .filter(|token| token.role == SyntaxRole::Comment)
    {
        let Some(comment) = source.get(token.start_byte..token.end_byte) else {
            continue;
        };
        let mut line_start = token.start_byte;
        for line in comment.split('\n') {
            if let Some(todo) = find_todo(line)
                && seen.insert(line_start + todo.keyword.start)
            {
                for (range, role) in todo_spans_in_line(line, &todo) {
                    let priority = todo_priority(role);
                    todos.push(TokenSpan {
                        start_byte: line_start + range.start,
                        end_byte: line_start + range.end,
                        role,
                        priority,
                    });
                }
            }
            line_start += line.len() + 1;
        }
    }
    tokens.extend(todos);
}

fn collect_inline_ranges(node: Node<'_>, ranges: &mut Vec<Range>) {
    match node.kind() {
        "inline" | "pipe_table_cell" => {
            ranges.push(node.range());
        }
        _ => {
            for idx in 0..node.named_child_count() {
                if let Some(child) = node.named_child(idx as u32) {
                    collect_inline_ranges(child, ranges);
                }
            }
        }
    }
}

impl SyntaxHighlighter {
    #[cfg(test)]
    pub(crate) fn compute_cache(
        buffer: &TextBuffer,
        language: SyntaxLanguage,
    ) -> Option<HighlightCache> {
        SyntaxParser::default().compute_cache(buffer, language)
    }

    pub fn visible_line_spans_cached(
        &self,
        language: Option<SyntaxLanguage>,
        first_line: usize,
        line_count: usize,
    ) -> Option<VisibleLineSyntaxSpans<'_>> {
        let language = language?;
        let cache = self
            .cache
            .as_ref()
            .filter(|cache| cache.language == language)?;
        Some(VisibleLineSyntaxSpans {
            line_spans: &cache.line_spans,
            first_line,
            line_count,
        })
    }

    pub fn visible_line_spans_for_display_cached(
        &self,
        language: Option<SyntaxLanguage>,
        first_line: usize,
        line_count: usize,
    ) -> Option<VisibleLineSyntaxSpans<'_>> {
        self.visible_line_spans_cached(language, first_line, line_count)
    }

    pub(crate) fn has_cache_for(&self, language: SyntaxLanguage) -> bool {
        !self.cache_stale
            && self
                .cache
                .as_ref()
                .is_some_and(|cache| cache.language == language)
    }

    pub(crate) fn mark_cache_stale(&mut self) {
        if self.cache.is_some() {
            self.cache_stale = true;
        }
    }

    pub(crate) fn clear_cache(&mut self) {
        self.cache = None;
        self.cache_stale = false;
        self.active_scope_cache = None;
    }

    /// Keep display spans attached to the edited text while the worker parses it.
    /// The edited tree is provisional and is used only for display scopes.
    pub(crate) fn rebase_cache(&mut self, buffer: &TextBuffer) {
        self.mark_cache_stale();
        if let Some(cache) = self.cache.as_mut() {
            cache.rebase(buffer);
        }
        self.active_scope_cache = None;
    }

    /// An existing newline can anchor the rebased edit outside the old comment.
    /// Colour its auto-inserted prefix while the background parser catches up.
    pub(crate) fn preserve_comment_prefix(&mut self, line: usize, end_byte: usize) {
        let Some(cache) = self.cache.as_mut() else {
            return;
        };
        let start_byte = leading_indent(&cache.source.line_string(line)).len();
        let Some(spans) = cache.line_spans.get_mut(line) else {
            return;
        };
        if start_byte >= end_byte
            || spans.iter().any(|span| {
                span.role == SyntaxRole::Comment
                    && span.start_byte <= start_byte
                    && span.end_byte >= end_byte
            })
        {
            return;
        }
        spans.push(LineSyntaxSpan {
            start_byte,
            end_byte,
            role: SyntaxRole::Comment,
            priority: 70,
        });
        spans.sort_by_key(|span| (span.start_byte, span.end_byte, span.priority));
    }

    #[cfg(test)]
    pub(crate) fn has_stale_cache_for(&self, language: SyntaxLanguage) -> bool {
        self.cache_stale
            && self
                .cache
                .as_ref()
                .is_some_and(|cache| cache.language == language)
    }

    #[cfg(test)]
    pub(crate) fn has_any_cache_for(&self, language: SyntaxLanguage) -> bool {
        self.cache
            .as_ref()
            .is_some_and(|cache| cache.language == language)
    }

    pub fn active_scope_for_display_cached(
        &mut self,
        buffer: &TextBuffer,
        language: Option<SyntaxLanguage>,
        analysis_version: u64,
        cursor: Pos,
    ) -> Option<SyntaxScope> {
        let language = language?;
        let cursor_char = buffer.pos_to_char(cursor);

        if let Some(cached) = self.active_scope_cache
            && cached.language == language
            && cached.analysis_version == analysis_version
            && cached.cursor_char == cursor_char
        {
            return cached.scope;
        }

        let config = language_config_for(language)?;
        let cursor_byte = buffer.char_to_byte(cursor_char);
        let scope = self
            .cached_node_at_byte(language, cursor_byte)
            .and_then(|node| active_scope_for_node(buffer, config, node, cursor_byte));
        self.active_scope_cache = Some(ActiveScopeCache {
            language,
            analysis_version,
            cursor_char,
            scope,
        });
        scope
    }

    pub fn visual_scope_lines_for_display_cached(
        &mut self,
        buffer: &TextBuffer,
        language: Option<SyntaxLanguage>,
        analysis_version: u64,
        selection: Selection,
    ) -> std::ops::Range<usize> {
        let (start, end) = selection.line_range();
        let mut lines = start..end.saturating_add(1);
        for position in [selection.anchor, selection.cursor] {
            if let Some(scope) =
                self.active_scope_for_display_cached(buffer, language, analysis_version, position)
            {
                lines.start = lines.start.min(scope.lines().start);
                lines.end = lines.end.max(scope.lines().end);
            }
        }
        lines
    }

    fn cached_node_at_byte(&self, language: SyntaxLanguage, byte: usize) -> Option<Node<'_>> {
        let cache = self
            .cache
            .as_ref()
            .filter(|cache| cache.language == language)?;
        let root = cache.tree.root_node();
        root.named_descendant_for_byte_range(byte, byte)
            .or_else(|| {
                byte.checked_sub(1)
                    .and_then(|previous| root.named_descendant_for_byte_range(previous, previous))
            })
    }

    /// The cached tree with the text it has been edited to match.
    fn parse_seed(&self) -> Option<(SyntaxLanguage, &TextBuffer, &Tree)> {
        let cache = self.cache.as_ref()?;
        Some((cache.language, &cache.source, &cache.tree))
    }

    pub(crate) fn replace_cache(&mut self, cache: Option<HighlightCache>) {
        self.cache = cache;
        self.cache_stale = false;
        self.active_scope_cache = None;
    }
}

impl<'a> VisibleLineSyntaxSpans<'a> {
    pub fn get(&self, row: usize) -> Option<&'a [LineSyntaxSpan]> {
        if row >= self.line_count {
            return None;
        }

        Some(
            self.line_spans
                .get(self.first_line.saturating_add(row))
                .map(Vec::as_slice)
                .unwrap_or(&[]),
        )
    }
}

impl std::ops::Index<usize> for VisibleLineSyntaxSpans<'_> {
    type Output = [LineSyntaxSpan];

    fn index(&self, index: usize) -> &Self::Output {
        self.get(index).expect("visible syntax row out of bounds")
    }
}

fn active_scope_for_node(
    buffer: &TextBuffer,
    config: &LanguageConfig,
    node: Node<'_>,
    cursor_byte: usize,
) -> Option<SyntaxScope> {
    let mut current = Some(node);
    let mut scope = None;
    while let Some(candidate) = current {
        if candidate.start_position().row < candidate.end_position().row {
            if let Some(body) = scope_body_for_node(buffer, config, candidate) {
                // Follow the same ownership chain from either the header or
                // the body, stopping when an outer construct owns another scope.
                if cursor_byte < body.start_byte() || scope.is_none_or(|scope| scope == body) {
                    scope = Some(candidate);
                } else {
                    break;
                }
            } else if structural_scope_pair_for_node(buffer, config, candidate).is_some() {
                if scope.is_some() {
                    break;
                }
                scope = Some(candidate);
            }
        }
        current = candidate.parent();
    }
    let owner = scope?;
    let extent = node_scope_pair(buffer, owner)?;
    let mut body = owner;
    while let Some(inner) = scope_body_for_node(buffer, config, body) {
        body = inner;
    }
    Some(SyntaxScope {
        extent,
        body: delimiter_wrapped_scope_pair(buffer, body).unwrap_or(extent),
    })
}

/// Find the body or trailing scoped expression owned by a syntax header.
/// Statement lists and delimited containers enclose scopes without owning their headers.
fn scope_body_for_node<'tree>(
    buffer: &TextBuffer,
    config: &LanguageConfig,
    node: Node<'tree>,
) -> Option<Node<'tree>> {
    if node.parent().is_none() || delimiter_wrapped_scope_pair(buffer, node).is_some() {
        return None;
    }
    if let Some(body) = node
        .child_by_field_name("body")
        .or_else(|| node.child_by_field_name("consequence"))
    {
        return Some(body);
    }

    let last_child_index = u32::try_from(node.named_child_count().checked_sub(1)?).ok()?;
    let child = node.named_child(last_child_index)?;
    let has_header = node.field_name_for_named_child(last_child_index).is_some()
        || node.child(0).is_some_and(|first| !first.is_named());
    (has_header
        && (structural_scope_pair_for_node(buffer, config, child).is_some()
            || scope_body_for_node(buffer, config, child).is_some()))
    .then_some(child)
}

fn structural_scope_pair_for_node(
    buffer: &TextBuffer,
    config: &LanguageConfig,
    node: Node<'_>,
) -> Option<SyntaxScopePair> {
    if node.start_position().row >= node.end_position().row {
        return None;
    }

    if let Some(pair) = delimiter_wrapped_scope_pair(buffer, node) {
        return Some(pair);
    }

    config
        .scope_kinds
        .contains(&node.kind())
        .then(|| node_scope_pair(buffer, node))
        .flatten()
}

fn delimiter_wrapped_scope_pair(buffer: &TextBuffer, node: Node<'_>) -> Option<SyntaxScopePair> {
    let start_pos = byte_to_pos(buffer, node.start_byte())?;
    let end_pos = byte_to_pos(buffer, node.end_byte().checked_sub(1)?)?;
    let start_char = buffer.char_at(start_pos)?;
    let end_char = buffer.char_at(end_pos)?;
    matches!((start_char, end_char), ('{', '}') | ('[', ']') | ('(', ')')).then_some(
        SyntaxScopePair {
            start: start_pos,
            end: end_pos,
        },
    )
}

fn node_scope_pair(buffer: &TextBuffer, node: Node<'_>) -> Option<SyntaxScopePair> {
    let last_pos = byte_to_pos(buffer, node.end_byte().checked_sub(1)?)?;
    Some(SyntaxScopePair {
        start: byte_to_pos(buffer, node.start_byte())?,
        end: Pos::new(last_pos.line.saturating_add(1), 0),
    })
}

fn byte_to_pos(buffer: &TextBuffer, byte_idx: usize) -> Option<Pos> {
    let char_idx = buffer.byte_to_char(byte_idx)?;
    Some(buffer.char_to_pos(char_idx))
}

pub fn language_for_path(path: Option<&Path>) -> Option<SyntaxLanguage> {
    config_language_for_path(path)
}

pub fn language_for_name(name: &str) -> Option<SyntaxLanguage> {
    let normalized = name.trim().to_ascii_lowercase();
    match normalized.as_str() {
        "c" => Some(SyntaxLanguage::C),
        "cpp" | "c++" | "cc" | "cxx" => Some(SyntaxLanguage::Cpp),
        "css" => Some(SyntaxLanguage::Css),
        "go" | "golang" => Some(SyntaxLanguage::Go),
        "html" => Some(SyntaxLanguage::Html),
        "javascript" | "js" | "jsx" | "mjs" | "cjs" => Some(SyntaxLanguage::JavaScript),
        "json" | "jsonc" => Some(SyntaxLanguage::Json),
        "lua" => Some(SyntaxLanguage::Lua),
        "markdown" | "md" => Some(SyntaxLanguage::Markdown),
        "python" | "py" => Some(SyntaxLanguage::Python),
        "rust" | "rs" => Some(SyntaxLanguage::Rust),
        "swift" => Some(SyntaxLanguage::Swift),
        "toml" => Some(SyntaxLanguage::Toml),
        "typescript" | "ts" => Some(SyntaxLanguage::TypeScript),
        "tsx" | "typescriptreact" => Some(SyntaxLanguage::Tsx),
        "yaml" | "yml" => Some(SyntaxLanguage::Yaml),
        "zig" => Some(SyntaxLanguage::Zig),
        _ => None,
    }
}

pub fn line_spans_for_source(
    source: &str,
    language: Option<SyntaxLanguage>,
) -> Option<Vec<Vec<LineSyntaxSpan>>> {
    let language = language?;
    let config = language_config_for(language)?;
    let mut engine = QuerySyntaxEngine::new(config)?;
    let (spans, _) = engine.parse_line_spans(source, None)?;
    Some(spans)
}

/// Highlights whole sources off the UI thread, keeping each language's compiled queries.
#[derive(Default)]
pub(crate) struct SourceHighlighter {
    engines: std::collections::HashMap<SyntaxLanguage, Option<QuerySyntaxEngine>>,
}

impl SourceHighlighter {
    pub(crate) fn line_spans(
        &mut self,
        source: &str,
        language: SyntaxLanguage,
    ) -> Option<Vec<Vec<LineSyntaxSpan>>> {
        let engine = self
            .engines
            .entry(language)
            .or_insert_with(|| QuerySyntaxEngine::new(language_config_for(language)?))
            .as_mut()?;
        engine
            .parse_line_spans(source, None)
            .map(|(spans, _)| spans)
    }
}

pub fn scope_guides_enabled(language: Option<SyntaxLanguage>) -> bool {
    !matches!(language, Some(SyntaxLanguage::Markdown))
}

pub(crate) fn auto_closing_tag(
    parser: &mut IndentParser,
    buffer: &TextBuffer,
    language: Option<SyntaxLanguage>,
    cursor: Pos,
) -> Option<String> {
    let language = language.filter(|language| {
        matches!(
            language,
            SyntaxLanguage::Html | SyntaxLanguage::JavaScript | SyntaxLanguage::Tsx
        )
    })?;
    let cursor_byte = buffer.char_to_byte(buffer.pos_to_char(cursor));
    let source = buffer.to_string();
    let remainder = source.get(cursor_byte..)?.trim_start();
    if remainder.starts_with(">") || remainder.starts_with("/>") {
        return None;
    }
    let tree = parser.parse_buffer(buffer, &source, language)?;
    let edit = string_edit(&source, cursor_byte, cursor_byte, ">");
    let mut source = source;
    source.insert(cursor_byte, '>');
    let tree = parser.reparse_edited(&tree, &edit, &source, language)?;
    let opening = opening_tag_at_byte(&tree, cursor_byte)?;
    let name_node = if language == SyntaxLanguage::Html {
        opening.named_child(0)
    } else {
        opening.child_by_field_name("name")
    };
    let name = name_node
        .map(|node| &source[node.byte_range()])
        .unwrap_or("");
    if language == SyntaxLanguage::Html && (name.is_empty() || is_html_void_tag(name)) {
        return None;
    }
    // A parser-recognised closing sibling may be separated by text or children.
    let mut sibling = opening.next_named_sibling();
    while let Some(node) = sibling {
        if matches!(node.kind(), "end_tag" | "jsx_closing_element") && !node.is_missing() {
            let closing_name = if language == SyntaxLanguage::Html {
                node.named_child(0)
            } else {
                node.child_by_field_name("name")
            };
            let closing_name = closing_name
                .map(|node| &source[node.byte_range()])
                .unwrap_or("");
            if closing_name == name
                || (language == SyntaxLanguage::Html && closing_name.eq_ignore_ascii_case(name))
            {
                return None;
            }
        }
        sibling = node.next_named_sibling();
    }
    Some(format!("</{name}>"))
}

fn is_html_void_tag(name: &str) -> bool {
    [
        "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param",
        "source", "track", "wbr",
    ]
    .iter()
    .any(|void| name.eq_ignore_ascii_case(void))
}

pub(crate) fn comment_delimiters_for_path(
    path: Option<&Path>,
) -> Option<(&'static str, &'static str)> {
    if path
        .and_then(Path::extension)
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("jsonc"))
    {
        return Some(("//", ""));
    }
    match language_for_path(path) {
        Some(
            SyntaxLanguage::C
            | SyntaxLanguage::Cpp
            | SyntaxLanguage::Go
            | SyntaxLanguage::JavaScript
            | SyntaxLanguage::Rust
            | SyntaxLanguage::Swift
            | SyntaxLanguage::TypeScript
            | SyntaxLanguage::Tsx
            | SyntaxLanguage::Zig,
        ) => Some(("//", "")),
        Some(SyntaxLanguage::Python | SyntaxLanguage::Toml | SyntaxLanguage::Yaml) => {
            Some(("#", ""))
        }
        Some(SyntaxLanguage::Lua) => Some(("--", "")),
        Some(SyntaxLanguage::Css) => Some(("/*", "*/")),
        Some(SyntaxLanguage::Html | SyntaxLanguage::Markdown) => Some(("<!--", "-->")),
        Some(SyntaxLanguage::Json) => None,
        None => {
            let path = path?;
            let filename = path.file_name()?.to_str()?;
            if matches!(
                filename,
                ".bashrc" | ".zshrc" | ".bash_profile" | ".zprofile" | ".env"
            ) || filename.starts_with(".env.")
            {
                return Some(("#", ""));
            }
            match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
                "sh" | "bash" | "zsh" | "fish" | "rb" | "r" | "pl" | "conf" | "env" | "nu" => {
                    Some(("#", ""))
                }
                "sql" => Some(("--", "")),
                "ini" | "cfg" | "scm" | "ss" | "lisp" | "el" | "clj" | "cljs" | "cljc" => {
                    Some((";", ""))
                }
                "java" | "cs" | "dart" | "swift" | "kt" | "kts" => Some(("//", "")),
                _ => None,
            }
        }
    }
}

pub(crate) struct NewlineInsert {
    pub text: String,
    pub cursor: Pos,
    pub comment_prefix_bytes: usize,
}

pub(crate) fn smart_newline_insert(
    parser: &mut IndentParser,
    buffer: &TextBuffer,
    path: Option<&Path>,
    cursor: Pos,
    indent_size: usize,
) -> Option<NewlineInsert> {
    let cursor = buffer.clamp_pos(cursor);
    let line = buffer.clamp_line(cursor.line);
    let line_text = buffer.line_string(line);
    let left = line_text.chars().take(cursor.col).collect::<String>();
    let right = line_text.chars().skip(cursor.col).collect::<String>();
    if let Some(info) = left.trim_start().strip_prefix("```")
        && !info.contains('`')
        && right.trim() == "```"
    {
        let indent = leading_indent(&line_text);
        return Some(NewlineInsert {
            text: format!("\n{indent}\n{indent}"),
            cursor: Pos::new(line + 1, indent.chars().count()),
            comment_prefix_bytes: 0,
        });
    }
    let language = language_for_path(path);
    let source = if language.is_some() {
        buffer.to_string()
    } else {
        String::new()
    };
    let tree = language.and_then(|language| parser.parse_buffer(buffer, &source, language));
    let cursor_byte = buffer.char_to_byte(buffer.pos_to_char(cursor));
    if let Some((prefix, closing)) =
        comment_continuation(parser, &source, tree.as_ref(), path, cursor_byte, &left)
    {
        let insert = if closing.is_some_and(|closing| right.trim_start().starts_with(closing)) {
            let closing_indent = leading_indent(&left);
            let margin = if closing == Some("*/") && !left.trim_start().starts_with('*') {
                " "
            } else {
                ""
            };
            format!("\n{prefix}\n{closing_indent}{margin}")
        } else {
            format!("\n{prefix}")
        };
        return Some(NewlineInsert {
            text: insert,
            cursor: Pos::new(line + 1, prefix.chars().count()),
            comment_prefix_bytes: prefix.len(),
        });
    }
    let Some(language) = language else {
        let indent = leading_indent(&left);
        return Some(NewlineInsert {
            text: format!("\n{indent}"),
            cursor: Pos::new(line + 1, indent.chars().count()),
            comment_prefix_bytes: 0,
        });
    };
    let tree = tree?;
    let mut virtual_source = source;
    let line_start = source_line_start_byte(&virtual_source, line)?;
    // Analyse the new blank line, rather than the existing line below the cursor.
    let replaced = line_start + left.len()..line_start + line_text.len();
    let edit = string_edit(&virtual_source, replaced.start, replaced.end, "\n");
    virtual_source.replace_range(replaced, "\n");
    let tree = parser.reparse_edited(&tree, &edit, &virtual_source, language)?;
    let base_indent = floored_indent(leading_indent(&line_text), indent_size);
    let inner_indent = indent_after_line(&virtual_source, &tree, language, line, indent_size)
        .unwrap_or_else(|| base_indent.clone());
    let right_trimmed = right.trim_start();
    let quote_split = quote_delimiter_split(&left, right_trimmed);
    if delimiter_split(&virtual_source, &tree, line, right_trimmed) || quote_split {
        let split_indent = if quote_split {
            let mut indent = base_indent.clone();
            indent.extend(std::iter::repeat_n(' ', indent_size));
            indent
        } else {
            inner_indent
        };
        let insert = format!("\n{split_indent}\n{base_indent}");
        let cursor = Pos::new(line + 1, split_indent.chars().count());
        return Some(NewlineInsert {
            text: insert,
            cursor,
            comment_prefix_bytes: 0,
        });
    }

    let mut indent =
        desired_indent_for_line_source(&virtual_source, &tree, language, line + 1, indent_size)?;
    if right.is_empty() && line + 1 < buffer.len_lines() {
        let next_text = buffer.line_string(line + 1);
        let next_trimmed = next_text.trim_start();
        if starts_with_closing_delimiter(next_trimmed) || starts_with_html_closing(next_trimmed) {
            let surrounding_indent = max_indent(
                &inner_indent,
                &floored_indent(leading_indent(&next_text), indent_size),
            );
            indent = max_indent(&indent, &surrounding_indent);
        }
    }
    Some(NewlineInsert {
        text: format!("\n{indent}"),
        cursor: Pos::new(line + 1, indent.chars().count()),
        comment_prefix_bytes: 0,
    })
}

fn comment_continuation(
    parser: &mut IndentParser,
    source: &str,
    tree: Option<&Tree>,
    path: Option<&Path>,
    cursor_byte: usize,
    left: &str,
) -> Option<(String, Option<&'static str>)> {
    let (opening, closing) = comment_delimiters_for_path(path)?;
    let indent = leading_indent(left);
    let content = &left[indent.len()..];
    let c_style_block = matches!(opening, "//" | "/*") && content.starts_with("/*");
    let comment_text = if let Some(tree) = tree {
        let byte = cursor_byte.checked_sub(1)?;
        let is_comment = |kind: &str| {
            matches!(
                kind,
                "comment" | "line_comment" | "block_comment" | "html_block"
            )
        };
        let comment = ancestor_at_byte(tree, byte, is_comment);
        let recovery_closer = if matches!(opening, "//" | "/*") && source.contains("/*") {
            Some("*/")
        } else if language_for_path(path) == Some(SyntaxLanguage::Lua) && source.contains("--[[") {
            Some("]]")
        } else if !closing.is_empty() && source.contains(opening) {
            Some(closing)
        } else {
            None
        };
        // Complete unfinished block comments only in the source used for analysis.
        let recovery_tree = if comment.is_none() && tree.root_node().has_error() {
            recovery_closer.and_then(|closing| {
                let closing = format!("\n{closing}");
                let edit = string_edit(source, source.len(), source.len(), &closing);
                parser.reparse_edited(
                    tree,
                    &edit,
                    &format!("{source}{closing}"),
                    language_for_path(path)?,
                )
            })
        } else {
            None
        };
        let comment =
            comment.or_else(|| ancestor_at_byte(recovery_tree.as_ref()?, byte, is_comment))?;
        source.get(comment.start_byte()..cursor_byte)?
    } else {
        // ponytail: without a grammar, only full-line prefixes; add a grammar for multiline strings.
        if !content.starts_with(opening) && !c_style_block {
            return None;
        }
        content
    };
    if !comment_text.starts_with(opening)
        && !(matches!(opening, "//" | "/*") && comment_text.starts_with("/*"))
    {
        return None;
    }
    let closing = if comment_text.starts_with("/*") {
        Some("*/")
    } else if comment_text.starts_with("<!--") {
        Some("-->")
    } else if language_for_path(path) == Some(SyntaxLanguage::Lua)
        && comment_text.starts_with("--[[")
    {
        Some("]]")
    } else {
        (!closing.is_empty()).then_some(closing)
    };
    if let Some(closing) = closing {
        if comment_text.trim_end().ends_with(closing) {
            return None;
        }
        let prefix = if closing == "*/" && !comment_text.contains('\n') {
            format!("{indent} * ")
        } else if closing == "*/" && content.starts_with('*') {
            let padding = leading_indent(&content[1..]);
            let padding = if padding.is_empty() { " " } else { padding };
            format!("{indent}*{padding}")
        } else {
            indent.to_string()
        };
        return Some((prefix, Some(closing)));
    }

    let rest = comment_text.strip_prefix(opening)?;
    let extra = rest.len()
        - rest
            .trim_start_matches(|character: char| opening.ends_with(character) || character == '!')
            .len();
    let marker = &comment_text[..opening.len() + extra];
    let padding = leading_indent(&rest[extra..]);
    let padding = if padding.is_empty() { " " } else { padding };
    Some((format!("{indent}{marker}{padding}"), None))
}

pub(crate) fn smart_open_line_insert(
    parser: &mut IndentParser,
    buffer: &TextBuffer,
    language: Option<SyntaxLanguage>,
    line: usize,
    above: bool,
    indent_size: usize,
) -> Option<(String, Pos)> {
    let language = language?;
    let source = buffer.to_string();
    let line = buffer.clamp_line(line);
    let insert_pos = if above {
        Pos::new(line, 0)
    } else {
        Pos::new(line, buffer.line_len_chars(line))
    };
    let insert_byte = source_line_start_byte(&source, insert_pos.line)?
        + buffer
            .line_string(insert_pos.line)
            .chars()
            .take(insert_pos.col)
            .map(char::len_utf8)
            .sum::<usize>();

    let tree = parser.parse_buffer(buffer, &source, language)?;
    let edit = string_edit(&source, insert_byte, insert_byte, "\n");
    let mut virtual_source = source;
    virtual_source.insert(insert_byte, '\n');
    let new_line = if above { line } else { line + 1 };
    let tree = parser.reparse_edited(&tree, &edit, &virtual_source, language)?;
    let indent =
        desired_indent_for_line_source(&virtual_source, &tree, language, new_line, indent_size)?;
    let insert = if above {
        format!("{indent}\n")
    } else {
        format!("\n{indent}")
    };

    Some((insert, Pos::new(new_line, indent.chars().count())))
}

pub(crate) fn desired_indent_for_line(
    parser: &mut IndentParser,
    buffer: &TextBuffer,
    language: Option<SyntaxLanguage>,
    line: usize,
    indent_size: usize,
) -> Option<String> {
    let language = language?;
    let source = buffer.to_string();
    let tree = parser.parse_buffer(buffer, &source, language)?;
    desired_indent_for_line_source(&source, &tree, language, line, indent_size)
}

fn desired_indent_for_line_source(
    source: &str,
    tree: &Tree,
    language: SyntaxLanguage,
    line: usize,
    indent_size: usize,
) -> Option<String> {
    let Some(prev_line) = line.checked_sub(1) else {
        return Some(String::new());
    };
    let mut lines = source.lines().skip(prev_line);
    let prev_text = lines.next().unwrap_or("");
    let line_text = lines.next().unwrap_or("");
    let next_text = lines.next();
    if language == SyntaxLanguage::Markdown {
        let previous_byte =
            source_line_start_byte(source, prev_line)? + leading_indent(prev_text).len();
        let in_code =
            ancestor_at_byte(tree, previous_byte, |kind| kind == "fenced_code_block").is_some();
        if !in_code && let Some(indent) = markdown_indent_after_line(prev_text) {
            return Some(indent);
        }
        let mut indent = leading_indent(prev_text).to_string();
        if in_code && opens_line(source, tree, language, prev_line) {
            indent.extend(std::iter::repeat_n(' ', indent_size));
        }
        if in_code && starts_with_closing_delimiter(line_text.trim_start()) {
            remove_one_indent_level(&mut indent, indent_size);
        }
        return Some(indent);
    }
    if prev_text.trim().is_empty() {
        if line_text.trim().is_empty()
            && let Some(next_text) = next_text
            && (starts_with_closing_delimiter(next_text.trim_start())
                || starts_with_html_closing(next_text.trim_start()))
        {
            let mut indent = floored_indent(leading_indent(next_text), indent_size);
            indent.extend(std::iter::repeat_n(' ', indent_size));
            return Some(indent);
        }
        return Some(floored_indent(leading_indent(prev_text), indent_size));
    }
    let mut indent = indent_after_line(source, tree, language, prev_line, indent_size)
        .unwrap_or_else(|| floored_indent(leading_indent(prev_text), indent_size));

    let trimmed = line_text.trim_start();
    if starts_with_closing_delimiter(trimmed) || starts_with_html_closing(trimmed) {
        remove_one_indent_level(&mut indent, indent_size);
    }

    Some(indent)
}

#[cfg(test)]
fn parse_tree(source: &str, language: SyntaxLanguage) -> Option<Tree> {
    let config = language_config_for(language)?;
    let mut parser = Parser::new();
    parser.set_language(&(config.grammar)()).ok()?;
    parser.parse(source, None)
}

fn indent_after_line(
    source: &str,
    tree: &Tree,
    language: SyntaxLanguage,
    line: usize,
    indent_size: usize,
) -> Option<String> {
    let text = source.lines().nth(line)?;
    let mut indent = floored_indent(leading_indent(text), indent_size);
    if opens_line(source, tree, language, line) {
        indent.extend(std::iter::repeat_n(' ', indent_size));
    }
    Some(indent)
}

fn opens_line(source: &str, tree: &Tree, language: SyntaxLanguage, line: usize) -> bool {
    let Some((ch, byte)) = trailing_significant_char(source, tree, line) else {
        return false;
    };
    if ch == '`' {
        return false;
    }
    if paired_closer_for(ch).is_some() {
        return true;
    }
    if language == SyntaxLanguage::Python && ch == ':' {
        return true;
    }
    if ch == '>'
        && let Some(opening) = opening_tag_at_byte(tree, byte)
    {
        let name = opening
            .named_child(0)
            .map(|node| &source[node.byte_range()])
            .unwrap_or("");
        return language != SyntaxLanguage::Html || !is_html_void_tag(name);
    }
    ch == ':' && node_kind_at_byte(tree, byte).is_some_and(|kind| kind.contains("mapping"))
}

fn delimiter_split(source: &str, tree: &Tree, line: usize, right_trimmed: &str) -> bool {
    let Some((ch, byte)) = trailing_significant_char(source, tree, line) else {
        return false;
    };
    if ch == '`' {
        return false;
    }
    paired_closer_for(ch).is_some_and(|closer| right_trimmed.starts_with(closer))
        || (ch == '>'
            && right_trimmed.starts_with("</")
            && opening_tag_at_byte(tree, byte).is_some())
}

fn opening_tag_at_byte(tree: &Tree, byte: usize) -> Option<tree_sitter::Node<'_>> {
    let delimiter = tree.root_node().descendant_for_byte_range(byte, byte + 1)?;
    let opening = delimiter.parent()?;
    (delimiter.kind() == ">"
        && matches!(opening.kind(), "start_tag" | "jsx_opening_element")
        && opening.end_byte() == byte + 1)
        .then_some(opening)
}

fn quote_delimiter_split(left: &str, right_trimmed: &str) -> bool {
    let Some((quote, byte_idx)) = trailing_non_whitespace_char(left) else {
        return false;
    };
    if !matches!(quote, '"' | '\'' | '`') || !right_trimmed.starts_with(quote) {
        return false;
    }
    quote == '`' || !is_escaped_at(left, byte_idx)
}

fn trailing_non_whitespace_char(text: &str) -> Option<(char, usize)> {
    text.char_indices()
        .rev()
        .find(|(_, ch)| !ch.is_whitespace())
        .map(|(idx, ch)| (ch, idx))
}

fn is_escaped_at(text: &str, byte_idx: usize) -> bool {
    let mut backslashes = 0usize;
    for ch in text[..byte_idx].chars().rev() {
        if ch == '\\' {
            backslashes += 1;
        } else {
            break;
        }
    }
    backslashes % 2 == 1
}

fn trailing_significant_char(source: &str, tree: &Tree, line: usize) -> Option<(char, usize)> {
    let line_start = source_line_start_byte(source, line)?;
    let line_text = source.lines().nth(line)?;
    for (byte_offset, ch) in line_text.char_indices().rev() {
        if ch.is_whitespace() {
            continue;
        }
        let byte = line_start + byte_offset;
        if is_string_or_comment_node(tree, byte) {
            continue;
        }
        return Some((ch, byte));
    }
    None
}

fn node_kind_at_byte(tree: &Tree, byte: usize) -> Option<&str> {
    tree.root_node()
        .named_descendant_for_byte_range(byte, byte)
        .map(|node| node.kind())
}

fn is_string_or_comment_node(tree: &Tree, byte: usize) -> bool {
    ancestor_at_byte(tree, byte, |kind| {
        kind.contains("string") || kind.contains("comment")
    })
    .is_some()
}

fn ancestor_at_byte<'tree>(
    tree: &'tree Tree,
    byte: usize,
    matches: impl Fn(&str) -> bool,
) -> Option<Node<'tree>> {
    let mut node = tree.root_node().named_descendant_for_byte_range(byte, byte);
    while let Some(current) = node {
        if matches(current.kind()) {
            return Some(current);
        }
        node = current.parent();
    }
    None
}

pub(crate) fn leading_indent(text: &str) -> &str {
    let end = text
        .char_indices()
        .find_map(|(idx, ch)| (!matches!(ch, ' ' | '\t')).then_some(idx))
        .unwrap_or(text.len());
    &text[..end]
}

fn floored_indent(indent: &str, indent_size: usize) -> String {
    " ".repeat(indent_width(indent) / indent_size * indent_size)
}

fn indent_width(indent: &str) -> usize {
    let mut col = 0usize;
    for ch in indent.chars() {
        match ch {
            '\t' => col += SOFT_TAB_WIDTH - (col % SOFT_TAB_WIDTH),
            ' ' => col += 1,
            _ => break,
        }
    }
    col
}

fn max_indent(left: &str, right: &str) -> String {
    if indent_width(left) >= indent_width(right) {
        left.to_string()
    } else {
        right.to_string()
    }
}

fn remove_one_indent_level(indent: &mut String, indent_size: usize) {
    if indent.ends_with('\t') {
        indent.pop();
        return;
    }

    let remove = indent
        .chars()
        .rev()
        .take_while(|ch| *ch == ' ')
        .take(indent_size)
        .count();
    for _ in 0..remove {
        indent.pop();
    }
}

fn paired_closer_for(ch: char) -> Option<char> {
    match ch {
        '{' => Some('}'),
        '[' => Some(']'),
        '(' => Some(')'),
        '<' => Some('>'),
        '`' => Some('`'),
        _ => None,
    }
}

fn starts_with_closing_delimiter(trimmed: &str) -> bool {
    trimmed
        .chars()
        .next()
        .is_some_and(|ch| matches!(ch, '}' | ']' | ')' | '>'))
}

fn starts_with_html_closing(trimmed: &str) -> bool {
    trimmed.starts_with("</")
}

fn markdown_indent_after_line(text: &str) -> Option<String> {
    let base_width = indent_width(leading_indent(text));
    let mut rest = &text[leading_indent(text).len()..];
    let mut continuation_width = base_width;
    let mut saw_block_quote = false;

    while let Some(after_marker) = rest.strip_prefix('>') {
        saw_block_quote = true;
        continuation_width += 1;
        rest = after_marker;
        if let Some(after_space) = rest.strip_prefix(' ') {
            continuation_width += 1;
            rest = after_space;
        }
        let nested = leading_indent(rest);
        continuation_width += indent_width(nested);
        rest = &rest[nested.len()..];
    }

    if let Some(marker_len) = markdown_list_marker_len(rest) {
        continuation_width = cell_width(
            &text[..text.len() - rest.len() + marker_len],
            TabPolicy::Fixed(SOFT_TAB_WIDTH as u16),
        ) as usize;
        return Some(" ".repeat(continuation_width));
    }

    saw_block_quote.then(|| " ".repeat(continuation_width))
}

fn markdown_list_marker_len(text: &str) -> Option<usize> {
    let marker_end = if text.starts_with(['-', '*', '+']) {
        1
    } else {
        let digit_end = text.bytes().take_while(u8::is_ascii_digit).count();
        if digit_end == 0 || !text[digit_end..].starts_with(['.', ')']) {
            return None;
        }
        digit_end + 1
    };
    let padding = leading_indent(&text[marker_end..]);
    (!padding.is_empty()).then_some(marker_end + padding.len())
}

fn source_line_start_byte(source: &str, line: usize) -> Option<usize> {
    let Some(previous_line) = line.checked_sub(1) else {
        return Some(0);
    };
    source
        .match_indices('\n')
        .nth(previous_line)
        .map(|(byte, _)| byte + 1)
}

pub fn draw_line_with_syntax(
    window: &mut dyn Window,
    viewport: LineViewport,
    source_line: &str,
    base_color: TextStyle,
    color_column: Option<(usize, minui::Color)>,
    style: &UiStyle,
    spans: &[LineSyntaxSpan],
) -> minui::Result<()> {
    let LineViewport {
        row,
        column: col,
        scroll_x,
        width: width_cells,
    } = viewport;

    if width_cells == 0 {
        return Ok(());
    }

    let mut line_cells = 0usize;
    let mut byte_idx = 0usize;
    let mut syntax_idx = 0usize;
    let visible_end = scroll_x.saturating_add(width_cells);
    let mut pending_start: Option<usize> = None;
    let mut pending_end = 0usize;
    let mut pending_visible_x = 0usize;
    let mut pending_style = Style::from(base_color);

    for g in source_line.graphemes(true) {
        let g_width = cell_width(g, TabPolicy::Fixed(4)) as usize;
        let start_cell = line_cells;
        let end_cell = line_cells.saturating_add(g_width);
        let start_byte = byte_idx;
        let end_byte = byte_idx.saturating_add(g.len());

        line_cells = end_cell;
        byte_idx = end_byte;

        if end_cell <= scroll_x {
            continue;
        }
        if start_cell >= visible_end {
            break;
        }

        let clipped_start = start_cell.max(scroll_x);
        let clipped_end = end_cell.min(visible_end);
        if clipped_start >= clipped_end {
            continue;
        }

        while syntax_idx < spans.len() && spans[syntax_idx].end_byte <= start_byte {
            syntax_idx += 1;
        }

        let text_style = syntax_style_for_range(
            base_color,
            style,
            &spans[syntax_idx..],
            start_byte,
            end_byte,
        );
        let visible_x = clipped_start.saturating_sub(scroll_x);
        let text_style = text_style.with_colors(apply_color_column(
            text_style.colors.unwrap_or(base_color.colors()),
            color_column,
            visible_x,
            clipped_end.saturating_sub(scroll_x),
        ));

        if g == "\t" {
            flush_pending_syntax_span(
                window,
                (row, col),
                source_line,
                pending_start.take(),
                pending_end,
                pending_visible_x,
                pending_style,
            )?;
            let spaces = " ".repeat(clipped_end.saturating_sub(clipped_start));
            window.write_str_styled(
                row,
                col.saturating_add(visible_x as u16),
                &spaces,
                text_style,
            )?;
            continue;
        }

        if clipped_start != start_cell || clipped_end != end_cell {
            continue;
        }

        if pending_start.is_some() && pending_style == text_style && pending_end == start_byte {
            pending_end = end_byte;
            continue;
        }

        flush_pending_syntax_span(
            window,
            (row, col),
            source_line,
            pending_start.take(),
            pending_end,
            pending_visible_x,
            pending_style,
        )?;
        pending_start = Some(start_byte);
        pending_end = end_byte;
        pending_visible_x = visible_x;
        pending_style = text_style;
    }

    flush_pending_syntax_span(
        window,
        (row, col),
        source_line,
        pending_start,
        pending_end,
        pending_visible_x,
        pending_style,
    )?;

    draw_color_column_gap(
        window,
        row,
        col,
        source_line,
        scroll_x,
        width_cells,
        color_column,
    )
}

fn flush_pending_syntax_span(
    window: &mut dyn Window,
    (row, col): (u16, u16),
    source_line: &str,
    start: Option<usize>,
    end: usize,
    visible_x: usize,
    style: Style,
) -> minui::Result<()> {
    let Some(start) = start else {
        return Ok(());
    };
    if start >= end {
        return Ok(());
    }

    window.write_str_styled(
        row,
        col.saturating_add(visible_x as u16),
        &source_line[start..end],
        style,
    )
}

pub fn syntax_style_for_range(
    base_color: TextStyle,
    style: &UiStyle,
    spans: &[LineSyntaxSpan],
    start_byte: usize,
    end_byte: usize,
) -> Style {
    let colors = best_span_for_range(spans, start_byte, end_byte)
        .map_or(base_color, |span| style.syntax.color_for(span.role));
    let mut text_style = base_color.format.apply_to(Style::from(colors.colors()));
    for span in spans
        .iter()
        .take_while(|span| span.start_byte < end_byte)
        .filter(|span| span.end_byte > start_byte)
    {
        text_style = style
            .syntax
            .color_for(span.role)
            .format
            .apply_to(text_style);
    }
    text_style
}

pub fn lexical_fallback_line_spans(source_line: &str) -> Vec<LineSyntaxSpan> {
    let mut spans = Vec::new();
    let bytes = source_line.as_bytes();
    let mut cursor = 0;

    while cursor < bytes.len() {
        if bytes[cursor].is_ascii_whitespace() {
            cursor += 1;
            continue;
        }

        if let Some(comment_end) = lexical_comment_end(bytes, cursor) {
            spans.push(LineSyntaxSpan {
                start_byte: cursor,
                end_byte: comment_end,
                role: SyntaxRole::Comment,
                priority: 10,
            });
            let comment = &source_line[cursor..comment_end];
            if let Some(todo) = find_todo(comment) {
                spans.extend(todo_spans_in_line(comment, &todo).into_iter().filter_map(
                    |(range, role)| {
                        (range.start < range.end).then_some(LineSyntaxSpan {
                            start_byte: cursor + range.start,
                            end_byte: cursor + range.end,
                            role,
                            priority: todo_priority(role),
                        })
                    },
                ));
            }
            if comment_end == bytes.len() {
                break;
            }
            cursor = comment_end;
            continue;
        }

        if matches!(bytes[cursor], b'"' | b'\'' | b'`') {
            let end = lexical_string_end(bytes, cursor);
            spans.push(LineSyntaxSpan {
                start_byte: cursor,
                end_byte: end,
                role: SyntaxRole::String,
                priority: 10,
            });
            cursor = end;
            continue;
        }

        if bytes[cursor].is_ascii_digit() {
            let end = lexical_number_end(bytes, cursor);
            spans.push(LineSyntaxSpan {
                start_byte: cursor,
                end_byte: end,
                role: SyntaxRole::Number,
                priority: 10,
            });
            cursor = end;
            continue;
        }

        if is_identifier_start(bytes[cursor]) {
            let end = lexical_identifier_end(bytes, cursor);
            let word = &source_line[cursor..end];
            if is_fallback_boolean(word) {
                spans.push(LineSyntaxSpan {
                    start_byte: cursor,
                    end_byte: end,
                    role: SyntaxRole::Boolean,
                    priority: 10,
                });
            } else if !is_fallback_keyword(word) && identifier_is_function_call(bytes, end) {
                spans.push(LineSyntaxSpan {
                    start_byte: cursor,
                    end_byte: end,
                    role: SyntaxRole::Function,
                    priority: 10,
                });
            }
            cursor = end;
            continue;
        }

        cursor += 1;
    }

    spans
}

fn lexical_comment_end(bytes: &[u8], cursor: usize) -> Option<usize> {
    match bytes.get(cursor..cursor.saturating_add(2)) {
        Some(b"//" | b"--") => Some(bytes.len()),
        Some(b"/*") => {
            let mut end = cursor + 2;
            while end + 1 < bytes.len() {
                if bytes[end] == b'*' && bytes[end + 1] == b'/' {
                    return Some(end + 2);
                }
                end += 1;
            }
            Some(bytes.len())
        }
        _ if matches!(bytes[cursor], b'#' | b';')
            && (cursor == 0 || bytes[cursor - 1].is_ascii_whitespace()) =>
        {
            Some(bytes.len())
        }
        _ => None,
    }
}

fn lexical_string_end(bytes: &[u8], start: usize) -> usize {
    let quote = bytes[start];
    let mut cursor = start + 1;
    while cursor < bytes.len() {
        if quote != b'`' && bytes[cursor] == b'\\' {
            cursor = (cursor + 2).min(bytes.len());
            continue;
        }
        if bytes[cursor] == quote {
            return cursor + 1;
        }
        cursor += 1;
    }
    bytes.len()
}

fn lexical_number_end(bytes: &[u8], start: usize) -> usize {
    if bytes[start] == b'0'
        && matches!(bytes.get(start + 1), Some(b'x' | b'X'))
        && bytes
            .get(start + 2)
            .is_some_and(|byte| byte.is_ascii_hexdigit())
    {
        let mut cursor = start + 3;
        while cursor < bytes.len() && bytes[cursor].is_ascii_hexdigit() {
            cursor += 1;
        }
        return cursor;
    }

    let mut cursor = start + 1;
    while cursor < bytes.len() && bytes[cursor].is_ascii_digit() {
        cursor += 1;
    }
    if cursor < bytes.len()
        && bytes[cursor] == b'.'
        && bytes
            .get(cursor + 1)
            .is_some_and(|byte| byte.is_ascii_digit())
    {
        cursor += 2;
        while cursor < bytes.len() && bytes[cursor].is_ascii_digit() {
            cursor += 1;
        }
    }
    cursor
}

fn lexical_identifier_end(bytes: &[u8], start: usize) -> usize {
    let mut cursor = start + 1;
    while cursor < bytes.len() && is_identifier_continue(bytes[cursor]) {
        cursor += 1;
    }
    cursor
}

fn is_identifier_start(byte: u8) -> bool {
    byte == b'_' || byte.is_ascii_alphabetic()
}

fn is_identifier_continue(byte: u8) -> bool {
    is_identifier_start(byte) || byte.is_ascii_digit()
}

fn identifier_is_function_call(bytes: &[u8], end: usize) -> bool {
    bytes.get(end) == Some(&b'(')
}

fn is_fallback_boolean(word: &str) -> bool {
    matches!(
        word,
        "true"
            | "false"
            | "True"
            | "False"
            | "TRUE"
            | "FALSE"
            | "null"
            | "nil"
            | "None"
            | "NULL"
            | "NIL"
            | "yes"
            | "no"
            | "on"
            | "off"
    )
}

fn is_fallback_keyword(word: &str) -> bool {
    matches!(
        word,
        "if" | "else"
            | "for"
            | "while"
            | "switch"
            | "return"
            | "fn"
            | "function"
            | "def"
            | "class"
            | "struct"
            | "enum"
            | "let"
            | "const"
            | "var"
            | "my"
            | "do"
            | "catch"
            | "try"
            | "match"
            | "case"
            | "new"
    )
}

fn draw_color_column_gap(
    window: &mut dyn Window,
    row: u16,
    col: u16,
    source_line: &str,
    scroll_x: usize,
    width_cells: usize,
    color_column: Option<(usize, minui::Color)>,
) -> minui::Result<()> {
    let Some((visible_col, bg)) = color_column else {
        return Ok(());
    };
    if visible_col >= width_cells {
        return Ok(());
    }

    let line_width = cell_width(source_line, TabPolicy::Fixed(4)) as usize;
    if line_width > scroll_x.saturating_add(visible_col) {
        return Ok(());
    }

    window.write_str_styled(
        row,
        col.saturating_add(visible_col as u16),
        " ",
        (TextStyle::new(minui::Color::Transparent, bg)).into(),
    )
}

fn compute_line_start_bytes(source: &str) -> Vec<usize> {
    let mut starts = vec![0];
    for (byte_idx, b) in source.bytes().enumerate() {
        if b == b'\n' {
            starts.push(byte_idx + 1);
        }
    }
    starts
}

fn collect_markdown_highlight_tokens(
    source: &str,
    line_starts: &[usize],
    tokens: &mut Vec<TokenSpan>,
) {
    for (line_idx, line_start) in line_starts.iter().copied().enumerate() {
        let line_end = line_starts
            .get(line_idx + 1)
            .copied()
            .map(|next| next.saturating_sub(1))
            .unwrap_or(source.len());
        let line = &source[line_start..line_end];
        let bytes = line.as_bytes();
        let mut cursor = 0;

        while let Some(open_offset) = find_markdown_highlight_delimiter(bytes, cursor) {
            let content_start = open_offset + 2;
            let Some(close_offset) = find_markdown_highlight_delimiter(bytes, content_start) else {
                break;
            };

            if close_offset > content_start {
                let start = line_start + open_offset;
                let end = line_start + close_offset + 2;
                if !source[line_start + content_start..line_start + close_offset]
                    .trim()
                    .is_empty()
                    && !token_overlaps_role(tokens.as_slice(), start, end, SyntaxRole::MarkdownCode)
                {
                    tokens.push(TokenSpan {
                        start_byte: start,
                        end_byte: end,
                        role: SyntaxRole::MarkdownHighlight,
                        priority: 180,
                    });
                }
            }

            cursor = close_offset + 2;
        }
    }
}

fn find_markdown_highlight_delimiter(bytes: &[u8], start: usize) -> Option<usize> {
    let mut cursor = start;
    while cursor + 1 < bytes.len() {
        if bytes[cursor] == b'='
            && bytes[cursor + 1] == b'='
            && !is_escaped_ascii_byte(bytes, cursor)
        {
            return Some(cursor);
        }
        cursor += 1;
    }
    None
}

fn is_escaped_ascii_byte(bytes: &[u8], idx: usize) -> bool {
    let mut slash_count = 0;
    let mut cursor = idx;
    while cursor > 0 && bytes[cursor - 1] == b'\\' {
        slash_count += 1;
        cursor -= 1;
    }
    slash_count % 2 == 1
}

fn token_overlaps_role(
    tokens: &[TokenSpan],
    start_byte: usize,
    end_byte: usize,
    role: SyntaxRole,
) -> bool {
    tokens.iter().any(|token| {
        token.role == role && token.start_byte < end_byte && token.end_byte > start_byte
    })
}

fn line_index_for_byte(line_starts: &[usize], byte: usize) -> usize {
    match line_starts.binary_search(&byte) {
        Ok(idx) => idx,
        Err(0) => 0,
        Err(idx) => idx - 1,
    }
}

fn push_token_to_lines(
    token: TokenSpan,
    line_starts: &[usize],
    source_len: usize,
    line_spans: &mut [Vec<LineSyntaxSpan>],
) {
    if token.start_byte >= token.end_byte || token.start_byte >= source_len {
        return;
    }

    let mut cursor = token.start_byte;
    let token_end = token.end_byte.min(source_len);

    while cursor < token_end {
        let line_idx = line_index_for_byte(line_starts, cursor);
        let line_start = line_starts[line_idx];
        let next_line_start = line_starts.get(line_idx + 1).copied().unwrap_or(source_len);
        let line_content_end = if line_idx + 1 < line_starts.len() {
            next_line_start.saturating_sub(1)
        } else {
            next_line_start
        };

        if cursor >= line_content_end {
            cursor = next_line_start;
            continue;
        }

        let seg_end = token_end.min(line_content_end);
        if seg_end > cursor {
            line_spans[line_idx].push(LineSyntaxSpan {
                start_byte: cursor.saturating_sub(line_start),
                end_byte: seg_end.saturating_sub(line_start),
                role: token.role,
                priority: token.priority,
            });
        }

        if seg_end >= token_end {
            break;
        }
        cursor = next_line_start;
    }
}

fn best_span_for_range(
    spans: &[LineSyntaxSpan],
    start_byte: usize,
    end_byte: usize,
) -> Option<&LineSyntaxSpan> {
    spans
        .iter()
        .take_while(|span| span.start_byte < end_byte)
        .filter(|span| span.end_byte > start_byte)
        .max_by_key(|span| (span.priority, span.end_byte.saturating_sub(span.start_byte)))
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use redox_core::{Pos, TextBuffer};

    use super::{LineSyntaxSpan, SyntaxHighlighter, SyntaxLanguage, language_for_path};
    use crate::ui::style::SyntaxRole;

    #[test]
    fn incremental_parser_matches_fresh_parses_across_edits_and_languages() {
        let mut parser = super::SyntaxParser::default();
        let cases = [
            (
                SyntaxLanguage::Rust,
                vec![
                    "fn main() { let café = 1; }\n",
                    "fn main() {\n let café = \"雪\";\n}\n",
                    "fn main() {\n /* comment */ let café = \"雪\";\n}\n",
                    "",
                    "fn other() {}",
                ],
            ),
            (
                SyntaxLanguage::Markdown,
                vec![
                    "# Title\n\n*text*\n",
                    "# Title\n\n**雪** and `code`\n",
                    "## Changed\n\n[text](url)\n",
                ],
            ),
            (
                SyntaxLanguage::Python,
                vec![
                    "def hello():\n    return 1\n",
                    "def hello():\n    return 'é'\n",
                    "# changed\ndef hello():\n    return 'é'\n",
                ],
            ),
            (
                SyntaxLanguage::Swift,
                vec![
                    "func greet() { print(\"hi\") }\n",
                    "func greet() {\n print(\"雪\")\n}\n",
                    "// changed\nfunc greet() {\n print(\"雪\")\n}\n",
                ],
            ),
            (SyntaxLanguage::Rust, vec!["fn switched_back() {}\n"]),
        ];
        for (language, edits) in cases {
            for text in edits {
                let buffer = TextBuffer::from_text(text);
                let incremental = parser.compute_cache(&buffer, language).unwrap();
                let fresh = SyntaxHighlighter::compute_cache(&buffer, language).unwrap();
                assert_eq!(
                    incremental.line_spans, fresh.line_spans,
                    "{language:?}: {text:?}"
                );
                assert_eq!(
                    incremental.tree.root_node().to_sexp(),
                    fresh.tree.root_node().to_sexp()
                );
            }
        }
    }

    /// Highlights `source` and returns the spans of `line_count` lines from `first_line`.
    fn highlighted_lines(
        language: SyntaxLanguage,
        source: &str,
        first_line: usize,
        line_count: usize,
    ) -> Vec<Vec<LineSyntaxSpan>> {
        let mut highlighter = SyntaxHighlighter::default();
        highlighter.replace_cache(SyntaxHighlighter::compute_cache(
            &TextBuffer::from_text(source),
            language,
        ));
        let spans = highlighter
            .visible_line_spans_cached(Some(language), first_line, line_count)
            .expect("spans");
        (0..line_count).map(|row| spans[row].to_vec()).collect()
    }

    /// Whether a `role` span covers at least `start..end`.
    fn covers(spans: &[LineSyntaxSpan], role: SyntaxRole, start: usize, end: usize) -> bool {
        spans
            .iter()
            .any(|span| span.role == role && span.start_byte <= start && span.end_byte >= end)
    }

    #[test]
    fn language_for_path_maps_extensions_case_insensitively() {
        let cases = [
            ("/tmp/main.rs", SyntaxLanguage::Rust),
            ("/tmp/MAIN.RS", SyntaxLanguage::Rust),
            ("/tmp/readme.md", SyntaxLanguage::Markdown),
            ("/tmp/readme.markdown", SyntaxLanguage::Markdown),
            ("/tmp/main.c", SyntaxLanguage::C),
            ("/tmp/main.h", SyntaxLanguage::C),
            ("/tmp/main.cc", SyntaxLanguage::Cpp),
            ("/tmp/main.cpp", SyntaxLanguage::Cpp),
            ("/tmp/main.cxx", SyntaxLanguage::Cpp),
            ("/tmp/style.css", SyntaxLanguage::Css),
            ("/tmp/main.go", SyntaxLanguage::Go),
            ("/tmp/index.html", SyntaxLanguage::Html),
            ("/tmp/index.htm", SyntaxLanguage::Html),
            ("/tmp/app.js", SyntaxLanguage::JavaScript),
            ("/tmp/app.jsx", SyntaxLanguage::JavaScript),
            ("/tmp/app.mjs", SyntaxLanguage::JavaScript),
            ("/tmp/config.json", SyntaxLanguage::Json),
            ("/tmp/init.lua", SyntaxLanguage::Lua),
            ("/tmp/main.py", SyntaxLanguage::Python),
            ("/tmp/main.pyi", SyntaxLanguage::Python),
            ("/tmp/Cargo.toml", SyntaxLanguage::Toml),
            ("/tmp/app.ts", SyntaxLanguage::TypeScript),
            ("/tmp/app.tsx", SyntaxLanguage::Tsx),
            ("/tmp/config.yaml", SyntaxLanguage::Yaml),
            ("/tmp/config.yml", SyntaxLanguage::Yaml),
            ("/tmp/main.ZIG", SyntaxLanguage::Zig),
            ("/tmp/main.SWIFT", SyntaxLanguage::Swift),
        ];

        for (path, language) in cases {
            assert_eq!(language_for_path(Some(Path::new(path))), Some(language));
        }
        assert_eq!(language_for_path(None), None);
    }

    #[test]
    fn markdown_inline_code_backtick_does_not_open_indent() {
        assert_eq!(
            super::desired_indent_for_line(
                &mut super::IndentParser::default(),
                &TextBuffer::from_text("`code`\n"),
                Some(SyntaxLanguage::Markdown),
                1,
                4,
            ),
            Some(String::new())
        );

        let tree = super::parse_tree("`", SyntaxLanguage::Markdown).expect("markdown tree");
        assert!(!super::delimiter_split("`", &tree, 0, "`"));
    }

    #[test]
    fn todo_keywords_in_comments_get_badges_and_message_colours() {
        use crate::todo::TodoKind;
        let source = "// TODO: tidy\nlet s = \"FIX: no\";\n/* first\n   HACK(me): block */\n";
        let lines = highlighted_lines(SyntaxLanguage::Rust, source, 0, 4);
        // The badge takes the space before `TODO:` and hides its colon.
        assert!(covers(&lines[0], SyntaxRole::Todo(TodoKind::Todo), 2, 8));
        assert!(covers(
            &lines[0],
            SyntaxRole::TodoColon(TodoKind::Todo),
            7,
            8
        ));
        assert!(covers(
            &lines[0],
            SyntaxRole::TodoMessage(TodoKind::Todo),
            9,
            13
        ));
        assert!(
            !lines[1]
                .iter()
                .any(|span| matches!(span.role, SyntaxRole::Todo(_)))
        );
        assert!(covers(&lines[3], SyntaxRole::Todo(TodoKind::Hack), 2, 12));
        assert!(covers(
            &lines[3],
            SyntaxRole::TodoColon(TodoKind::Hack),
            11,
            12
        ));
        assert!(covers(
            &lines[3],
            SyntaxRole::TodoMessage(TodoKind::Hack),
            13,
            18
        ));

        let fallback = super::lexical_fallback_line_spans("value = 1 # NOTE: why");
        assert!(covers(&fallback, SyntaxRole::Todo(TodoKind::Note), 11, 17));
    }

    #[test]
    fn line_comments_and_strings_are_highlighted() {
        for (language, source, end) in [
            (SyntaxLanguage::Rust, "// comment\n", 10),
            (SyntaxLanguage::Go, "// comment\n", 10),
            (SyntaxLanguage::C, "// comment\n", 10),
            (SyntaxLanguage::Zig, "// comment\n", 10),
            (SyntaxLanguage::Swift, "// comment\n", 10),
            (SyntaxLanguage::Python, "# comment\n", 9),
        ] {
            let lines = highlighted_lines(language, source, 0, 1);
            assert!(
                covers(&lines[0], SyntaxRole::Comment, 0, end),
                "{language:?} comment"
            );
        }

        let lines = highlighted_lines(SyntaxLanguage::Rust, "let s = \"hello\";\n", 0, 1);
        assert!(covers(&lines[0], SyntaxRole::String, 8, 15));
    }

    #[test]
    fn cpp_uses_c_and_cpp_highlight_queries() {
        let lines = highlighted_lines(
            SyntaxLanguage::Cpp,
            "auto value = nullptr; // comment\n",
            0,
            1,
        );

        assert!(lines[0].iter().any(|span| {
            span.role == SyntaxRole::Type && span.start_byte == 0 && span.end_byte == 4
        }));
        assert!(covers(&lines[0], SyntaxRole::Comment, 22, 32));
    }

    #[test]
    fn new_tree_sitter_languages_highlight_basic_tokens() {
        let cases = [
            (SyntaxLanguage::Css, "body { color: red; }\n"),
            (SyntaxLanguage::Html, "<div class=\"note\">hi</div>\n"),
            (SyntaxLanguage::JavaScript, "const value = true;\n"),
            (SyntaxLanguage::Json, "{\"enabled\": true}\n"),
            (SyntaxLanguage::Lua, "local value = true\nprint(value)\n"),
            (SyntaxLanguage::Toml, "[package]\nname = \"redox\"\n"),
            (
                SyntaxLanguage::TypeScript,
                "type User = { name: string };\n",
            ),
            (
                SyntaxLanguage::Tsx,
                "const el = <Button label=\"Save\" />;\n",
            ),
            (SyntaxLanguage::Yaml, "name: redox\n"),
        ];

        for (language, source) in cases {
            assert!(
                !highlighted_lines(language, source, 0, 1)[0].is_empty(),
                "{language:?} should produce at least one highlight span"
            );
        }
    }

    #[test]
    fn swift_highlights_keywords_literals_and_identifiers() {
        let source = "import Foundation\n@MainActor public func greet(name: String) async -> String {\n    let enabled = true\n    let ratio = 1.5\n    print(name)\n    return \"hello\"\n}\n";
        let tree = super::parse_tree(source, SyntaxLanguage::Swift).unwrap();
        assert!(!tree.root_node().has_error());
        let lines = highlighted_lines(SyntaxLanguage::Swift, source, 0, 7);
        for (line, token, expected_role) in [
            (0, "import", SyntaxRole::KeywordImport),
            (1, "MainActor", SyntaxRole::Attribute),
            (1, "public", SyntaxRole::Keyword),
            (1, "func", SyntaxRole::Keyword),
            (1, "greet", SyntaxRole::FunctionMethod),
            (1, "name", SyntaxRole::VariableParameter),
            (1, "String", SyntaxRole::Type),
            (1, "async", SyntaxRole::Keyword),
            (2, "enabled", SyntaxRole::Property),
            (2, "true", SyntaxRole::Boolean),
            (3, "1.5", SyntaxRole::Float),
            (4, "print", SyntaxRole::Function),
            (5, "return", SyntaxRole::Keyword),
            (5, "hello", SyntaxRole::String),
        ] {
            let start = source.lines().nth(line).unwrap().find(token).unwrap();
            assert_eq!(
                super::best_span_for_range(&lines[line], start, start + token.len())
                    .map(|span| span.role),
                Some(expected_role),
                "{token} on line {line}"
            );
        }
        assert_eq!(
            super::language_for_name("swift"),
            Some(SyntaxLanguage::Swift)
        );
        assert_eq!(
            super::comment_delimiters_for_path(Some(Path::new("main.swift"))),
            Some(("//", ""))
        );
    }

    #[test]
    fn zig_highlights_keywords_literals_and_identifiers() {
        let source = "pub fn demo(value: u32) void {\n    const message = \"hello\";\n    const enabled = true;\n    const ratio = 1.5;\n    const letter = 'a';\n    demo(@as(u32, 42));\n}\n";
        let tree = super::parse_tree(source, SyntaxLanguage::Zig).unwrap();
        assert!(!tree.root_node().has_error());
        let lines = highlighted_lines(SyntaxLanguage::Zig, source, 0, 7);
        for (line, token, expected_role) in [
            (0, "pub", SyntaxRole::Keyword),
            (0, "fn", SyntaxRole::Keyword),
            (0, "demo", SyntaxRole::Function),
            (0, "value", SyntaxRole::VariableParameter),
            (0, "u32", SyntaxRole::TypeBuiltin),
            (1, "message", SyntaxRole::Property),
            (1, "\"hello\"", SyntaxRole::String),
            (2, "true", SyntaxRole::Boolean),
            (3, "1.5", SyntaxRole::Float),
            (4, "'a'", SyntaxRole::Character),
            (5, "demo", SyntaxRole::Function),
            (5, "@as", SyntaxRole::FunctionMacro),
            (5, "42", SyntaxRole::Number),
        ] {
            let start = source.lines().nth(line).unwrap().find(token).unwrap();
            assert_eq!(
                super::best_span_for_range(&lines[line], start, start + token.len())
                    .map(|span| span.role),
                Some(expected_role),
                "{token} on line {line}"
            );
        }
        assert_eq!(super::language_for_name("zig"), Some(SyntaxLanguage::Zig));
        assert_eq!(
            super::comment_delimiters_for_path(Some(Path::new("main.zig"))),
            Some(("//", ""))
        );
    }

    #[test]
    fn typescript_combines_javascript_and_typescript_highlight_queries() {
        let lines = highlighted_lines(
            SyntaxLanguage::TypeScript,
            "export type User = { name: string };\nconst label = format(user.name, \"ok\");\n",
            0,
            2,
        );
        let has = |row: usize, role| lines[row].iter().any(|span| span.role == role);

        assert!(has(0, SyntaxRole::Keyword));
        assert!(has(0, SyntaxRole::TypeBuiltin));
        assert!(has(1, SyntaxRole::Function));
        assert!(has(1, SyntaxRole::String));
    }

    #[test]
    fn markdown_constructs_are_highlighted() {
        // (source, first line, line count, [(row, role, start, end)])
        type Case = (
            &'static str,
            usize,
            usize,
            &'static [(usize, SyntaxRole, usize, usize)],
        );
        let cases: [Case; 6] = [
            (
                "# Title\n\nBody\n",
                0,
                1,
                &[(0, SyntaxRole::MarkdownHeading, 0, 7)],
            ),
            (
                "This is *italic*, **bold**, and `code`.\n",
                0,
                1,
                &[
                    (0, SyntaxRole::MarkdownEmphasis, 8, 16),
                    (0, SyntaxRole::MarkdownStrong, 18, 26),
                    (0, SyntaxRole::MarkdownCode, 32, 38),
                ],
            ),
            (
                "```rust\nlet answer = 42;\n```\n",
                1,
                1,
                &[(0, SyntaxRole::MarkdownCode, 0, 16)],
            ),
            (
                "---\ntitle: Redox\n---\n\n# Title\n",
                0,
                3,
                &[
                    (0, SyntaxRole::MarkdownFrontmatter, 0, 3),
                    (1, SyntaxRole::MarkdownFrontmatter, 0, 12),
                ],
            ),
            (
                "[Redox](https://example.com)\n",
                0,
                1,
                &[(0, SyntaxRole::MarkdownLink, 0, 28)],
            ),
            (
                "* item\n- other\n",
                0,
                2,
                &[
                    (0, SyntaxRole::MarkdownListMarker, 0, 1),
                    (1, SyntaxRole::MarkdownListMarker, 0, 1),
                ],
            ),
        ];

        for (source, first_line, line_count, expected) in cases {
            let lines = highlighted_lines(SyntaxLanguage::Markdown, source, first_line, line_count);
            for &(row, role, start, end) in expected {
                assert!(
                    covers(&lines[row], role, start, end),
                    "{role:?} in {source:?}"
                );
            }
        }

        let lines = highlighted_lines(
            SyntaxLanguage::Markdown,
            "Keep ==this== bright, not `==this==`.\n",
            0,
            1,
        );
        let marked: Vec<_> = lines[0]
            .iter()
            .filter(|span| span.role == SyntaxRole::MarkdownHighlight)
            .map(|span| (span.start_byte, span.end_byte))
            .collect();
        assert_eq!(marked, [(5, 13)]);
    }

    #[test]
    fn lexical_fallback_highlights_basic_code_shapes() {
        let spans = super::lexical_fallback_line_spans(
            "answer = call_one(\"text // no\", true, 42) // comment",
        );

        assert!(spans.iter().any(|span| {
            span.role == SyntaxRole::Function && span.start_byte == 9 && span.end_byte == 17
        }));
        assert!(spans.iter().any(|span| {
            span.role == SyntaxRole::String && span.start_byte == 18 && span.end_byte == 30
        }));
        assert!(spans.iter().any(|span| {
            span.role == SyntaxRole::Boolean && span.start_byte == 32 && span.end_byte == 36
        }));
        assert!(spans.iter().any(|span| {
            span.role == SyntaxRole::Number && span.start_byte == 38 && span.end_byte == 40
        }));
        assert!(spans.iter().any(|span| {
            span.role == SyntaxRole::Comment && span.start_byte == 42 && span.end_byte == 52
        }));
    }

    #[test]
    fn lexical_fallback_hash_and_semicolon_comments_need_boundary() {
        let code_spans = super::lexical_fallback_line_spans("foo(); bar();");

        assert!(
            !code_spans
                .iter()
                .any(|span| span.role == SyntaxRole::Comment)
        );

        let hash_spans = super::lexical_fallback_line_spans("value # comment");
        assert!(hash_spans.iter().any(|span| {
            span.role == SyntaxRole::Comment && span.start_byte == 6 && span.end_byte == 15
        }));

        let semicolon_spans = super::lexical_fallback_line_spans("  ; comment");
        assert!(semicolon_spans.iter().any(|span| {
            span.role == SyntaxRole::Comment && span.start_byte == 2 && span.end_byte == 11
        }));
    }

    #[test]
    fn lexical_fallback_ignores_keywords_that_look_like_calls() {
        let spans = super::lexical_fallback_line_spans("if (enabled) run(0x10, nil);");

        assert!(
            !spans
                .iter()
                .any(|span| span.role == SyntaxRole::Function && span.start_byte == 0)
        );
        assert!(spans.iter().any(|span| {
            span.role == SyntaxRole::Function && span.start_byte == 13 && span.end_byte == 16
        }));
        assert!(spans.iter().any(|span| {
            span.role == SyntaxRole::Number && span.start_byte == 17 && span.end_byte == 21
        }));
        assert!(spans.iter().any(|span| {
            span.role == SyntaxRole::Boolean && span.start_byte == 23 && span.end_byte == 26
        }));
    }

    #[test]
    fn lexical_fallback_requires_function_paren_to_touch_identifier() {
        let spans = super::lexical_fallback_line_spans("call_now(1); not_a_call (2);");

        assert!(spans.iter().any(|span| {
            span.role == SyntaxRole::Function && span.start_byte == 0 && span.end_byte == 8
        }));
        assert!(
            !spans
                .iter()
                .any(|span| span.role == SyntaxRole::Function && span.start_byte == 13)
        );
    }

    #[test]
    fn active_scope_pair_uses_multiline_structural_node() {
        let mut highlighter = SyntaxHighlighter::default();
        let buffer = TextBuffer::from_text("fn main() {\n    println!(\"hi\");\n}\n");
        highlighter.replace_cache(SyntaxHighlighter::compute_cache(
            &buffer,
            SyntaxLanguage::Rust,
        ));
        let scope = highlighter
            .active_scope_for_display_cached(
                &buffer,
                Some(SyntaxLanguage::Rust),
                0,
                Pos::new(1, 15),
            )
            .expect("scope");

        assert_eq!(scope.body.start, Pos::new(0, 10));
        assert_eq!(scope.body.end, Pos::new(2, 0));
    }

    #[test]
    fn stale_active_scope_for_display_follows_cursor() {
        let mut highlighter = SyntaxHighlighter::default();
        let buffer = TextBuffer::from_text("fn main() {\n    println!(\"hi\");\n}\n");
        highlighter.replace_cache(SyntaxHighlighter::compute_cache(
            &buffer,
            SyntaxLanguage::Rust,
        ));
        let cursor = Pos::new(1, 15);
        let scope = highlighter
            .active_scope_for_display_cached(&buffer, Some(SyntaxLanguage::Rust), 0, cursor)
            .expect("scope");

        highlighter.mark_cache_stale();

        assert_eq!(
            highlighter.active_scope_for_display_cached(
                &buffer,
                Some(SyntaxLanguage::Rust),
                1,
                cursor,
            ),
            Some(scope)
        );
        assert_eq!(
            highlighter.active_scope_for_display_cached(
                &buffer,
                Some(SyntaxLanguage::Rust),
                1,
                Pos::new(1, 16),
            ),
            Some(scope)
        );
    }

    #[test]
    fn stale_visible_line_spans_for_display_reuse_previous_cache() {
        let buffer = TextBuffer::from_text("// note\n");
        let mut highlighter = SyntaxHighlighter::default();
        highlighter.replace_cache(SyntaxHighlighter::compute_cache(
            &buffer,
            SyntaxLanguage::Rust,
        ));

        highlighter.mark_cache_stale();

        let spans = highlighter
            .visible_line_spans_for_display_cached(Some(SyntaxLanguage::Rust), 0, 1)
            .expect("stale display cache should still be available");
        assert!(
            spans[0]
                .iter()
                .any(|span| span.role == SyntaxRole::Comment && span.start_byte == 0)
        );
    }

    #[test]
    fn pending_highlights_follow_edits_without_changing_existing_colors() {
        let cases = [
            (
                SyntaxLanguage::Rust,
                "#[derive(Debug)]\nstruct Café;\n",
                vec![
                    "#[derive(Debug, Clone)]\nstruct Café;\n",
                    "\n#[derive(Debug, Clone)]\nstruct Café;\n",
                ],
            ),
            (
                SyntaxLanguage::Markdown,
                "---\ntitle: \"café\"\n---\n\n```rust\nlet value = \"text\";\n```\n",
                vec![
                    "---\ntitle: \"café noir\"\n---\n\n```rust\nlet value = \"text\";\n```\n",
                    "---\ntitle: \"café noir\"\n---\n\n```rust\nlet value = \"more text\";\n```\n",
                ],
            ),
            (
                SyntaxLanguage::Rust,
                "fn main() {\n    /* first\n       second */\n    // café\n}\n",
                vec![
                    "fn main() {\n\n    /* first\n       second */\n    // café\n}\n",
                    "fn main() {\n\n        /* first\n           second */\n        // café\n}\n",
                    "fn main() {\n\n        // café\n        /* first\n           second */\n}\n",
                    "fn main() {\n\n        // café noir\n        /* first\n           second */\n}\n",
                    "fn main() {\n\n        // café\n        /* first\n           second */\n}\n",
                ],
            ),
            (
                SyntaxLanguage::Rust,
                "/*\nfoo();\n*/\nfoo();\n",
                vec!["    /*\n    foo();\n    */\n    foo();\n"],
            ),
            (
                SyntaxLanguage::Rust,
                "let value = \"café\";",
                vec!["let value = \"cafété\";", "let value = \"café\";"],
            ),
            (
                SyntaxLanguage::Rust,
                "// first\n// second\n",
                vec!["// first second\n", "// first\n// second\n"],
            ),
        ];
        for (language, initial, edits) in cases {
            let mut highlighter = SyntaxHighlighter::default();
            highlighter.replace_cache(SyntaxHighlighter::compute_cache(
                &TextBuffer::from_text(initial),
                language,
            ));
            for edited in edits {
                let buffer = TextBuffer::from_text(edited);
                highlighter.rebase_cache(&buffer);
                assert!(highlighter.has_stale_cache_for(language));
                let expected =
                    SyntaxHighlighter::compute_cache(&buffer, language).expect("fresh parse");
                let pending = highlighter
                    .visible_line_spans_for_display_cached(Some(language), 0, buffer.len_lines())
                    .expect("pending display");
                for line in 0..buffer.len_lines() {
                    for (byte, character) in buffer.line_string(line).char_indices() {
                        if character.is_whitespace() {
                            continue;
                        }
                        let role = |spans: &[super::LineSyntaxSpan]| {
                            super::best_span_for_range(spans, byte, byte + character.len_utf8())
                                .map(|span| span.role)
                        };
                        assert_eq!(
                            role(&pending[line]),
                            role(&expected.line_spans[line]),
                            "{language:?}, line {line}, byte {byte}: {edited:?}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn new_brace_languages_use_tree_sitter_scope_nodes() {
        let cases = [
            (
                SyntaxLanguage::Swift,
                "func greet() {\n    print(\"hi\")\n}\n",
                Pos::new(0, 13),
            ),
            (
                SyntaxLanguage::Zig,
                "pub fn main() void {\n    return;\n}\n",
                Pos::new(0, 19),
            ),
            (
                SyntaxLanguage::C,
                "int main() {\n    return 0;\n}\n",
                Pos::new(0, 11),
            ),
            (
                SyntaxLanguage::Cpp,
                "int main() {\n    return 0;\n}\n",
                Pos::new(0, 11),
            ),
            (
                SyntaxLanguage::Go,
                "func main() {\n    println(\"hi\")\n}\n",
                Pos::new(0, 12),
            ),
            (
                SyntaxLanguage::Css,
                "body {\n    color: red;\n}\n",
                Pos::new(0, 5),
            ),
            (
                SyntaxLanguage::JavaScript,
                "if (value) {\n    run();\n}\n",
                Pos::new(0, 11),
            ),
            (
                SyntaxLanguage::Json,
                "{\n  \"enabled\": true\n}\n",
                Pos::new(0, 0),
            ),
            (
                SyntaxLanguage::TypeScript,
                "if (value) {\n    run();\n}\n",
                Pos::new(0, 11),
            ),
            (
                SyntaxLanguage::Tsx,
                "if (value) {\n    run();\n}\n",
                Pos::new(0, 11),
            ),
            (
                SyntaxLanguage::Toml,
                "values = [\n  \"redox\"\n]\n",
                Pos::new(0, 9),
            ),
        ];

        for (language, source, expected_start) in cases {
            let mut highlighter = SyntaxHighlighter::default();
            let buffer = TextBuffer::from_text(source);
            highlighter.replace_cache(SyntaxHighlighter::compute_cache(&buffer, language));
            let scope = highlighter
                .active_scope_for_display_cached(&buffer, Some(language), 0, Pos::new(1, 4))
                .expect("scope");

            assert_eq!(scope.body.start, expected_start);
            assert_eq!(scope.body.end, Pos::new(2, 0));
        }
    }

    #[test]
    fn lua_uses_tree_sitter_scope_nodes() {
        let mut highlighter = SyntaxHighlighter::default();
        let buffer = TextBuffer::from_text("function main()\n    print(\"hi\")\nend\n");
        highlighter.replace_cache(SyntaxHighlighter::compute_cache(
            &buffer,
            SyntaxLanguage::Lua,
        ));
        let scope = highlighter
            .active_scope_for_display_cached(&buffer, Some(SyntaxLanguage::Lua), 0, Pos::new(1, 4))
            .expect("lua scope");

        assert_eq!(scope.body.start, Pos::new(0, 0));
        assert_eq!(scope.body.end, Pos::new(3, 0));
    }

    #[test]
    fn tag_and_whitespace_languages_use_tree_sitter_scope_nodes() {
        let cases = [
            (
                SyntaxLanguage::Html,
                "<main>\n  <p>Text</p>\n</main>\n",
                Pos::new(0, 0),
                3,
            ),
            (
                SyntaxLanguage::Yaml,
                "root:\n  child: value\n",
                Pos::new(1, 2),
                2,
            ),
        ];

        for (language, source, expected_start, expected_end_line) in cases {
            let mut highlighter = SyntaxHighlighter::default();
            let buffer = TextBuffer::from_text(source);
            highlighter.replace_cache(SyntaxHighlighter::compute_cache(&buffer, language));
            let scope = highlighter
                .active_scope_for_display_cached(&buffer, Some(language), 0, Pos::new(1, 4))
                .expect("scope");

            assert_eq!(scope.body.start, expected_start);
            assert_eq!(scope.body.end.line, expected_end_line);
        }
    }

    #[test]
    fn python_active_scope_pair_uses_tree_sitter_node_range() {
        let mut highlighter = SyntaxHighlighter::default();
        let buffer = TextBuffer::from_text("def main():\n    print(\"hi\")\n    return 1\n");
        highlighter.replace_cache(SyntaxHighlighter::compute_cache(
            &buffer,
            SyntaxLanguage::Python,
        ));
        let scope = highlighter
            .active_scope_for_display_cached(
                &buffer,
                Some(SyntaxLanguage::Python),
                0,
                Pos::new(1, 8),
            )
            .expect("scope");

        assert_eq!(scope.body.start, Pos::new(0, 0));
        assert_eq!(scope.body.end.line, 3);
    }

    #[test]
    fn python_clause_scope_pairs_use_clause_node_ranges() {
        let cases = [
            (
                "try:\n    risky()\nexcept ValueError:\n    recover()\n",
                Pos::new(3, 4),
                Pos::new(2, 0),
            ),
            (
                "try:\n    risky()\nexcept* ValueError:\n    recover()\n",
                Pos::new(3, 4),
                Pos::new(2, 0),
            ),
            (
                "try:\n    risky()\nexcept ValueError:\n    recover()\nelse:\n    ok()\n",
                Pos::new(5, 4),
                Pos::new(4, 0),
            ),
            (
                "try:\n    risky()\nfinally:\n    done()\n",
                Pos::new(3, 4),
                Pos::new(2, 0),
            ),
        ];

        for (source, cursor, expected_start) in cases {
            let mut highlighter = SyntaxHighlighter::default();
            let buffer = TextBuffer::from_text(source);
            highlighter.replace_cache(SyntaxHighlighter::compute_cache(
                &buffer,
                SyntaxLanguage::Python,
            ));
            let scope = highlighter
                .active_scope_for_display_cached(&buffer, Some(SyntaxLanguage::Python), 0, cursor)
                .expect("scope");

            assert_eq!(scope.body.start, expected_start, "{source}");
            assert_eq!(scope.body.end.line, cursor.line + 1, "{source}");
        }
    }

    #[test]
    fn markdown_active_scope_pair_uses_tree_sitter_section() {
        let mut highlighter = SyntaxHighlighter::default();
        let buffer = TextBuffer::from_text("# Title\n\nBody\n");
        highlighter.replace_cache(SyntaxHighlighter::compute_cache(
            &buffer,
            SyntaxLanguage::Markdown,
        ));
        let scope = highlighter
            .active_scope_for_display_cached(
                &buffer,
                Some(SyntaxLanguage::Markdown),
                0,
                Pos::new(2, 1),
            )
            .expect("scope");

        assert_eq!(scope.body.start, Pos::new(0, 0));
        assert_eq!(scope.body.end.line, 3);
    }
}
