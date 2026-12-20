use crate::ui::render::LineViewport;
use crate::ui::text_style::TextStyle;
use std::cmp::Reverse;
use std::collections::{BTreeMap, BinaryHeap};

use minui::{Color, ColorPair, Style, TabPolicy, Window, cell_width};
use redox_core::{Pos, TextBuffer, TextDiff};
use unicode_segmentation::UnicodeSegmentation;

use crate::ui::{
    UiStyle,
    syntax::{LineSyntaxSpan, SyntaxScope, SyntaxScopePair, syntax_style_for_range},
};

#[derive(Clone, Copy)]
pub(crate) struct LineDecorations<'a> {
    pub search_cells: &'a [bool],
    pub error_cells: &'a [bool],
    pub current_cells: &'a [bool],
    pub search_style: TextStyle,
    pub current_style: TextStyle,
    pub error_style: TextStyle,
    pub text_sweep: Option<TextSweep<'a>>,
    pub jump_highlight: Option<HighlightFade>,
    pub delimiter_blink: Option<(usize, HighlightFade)>,
    pub undo_redo_highlight: Option<(&'a [bool], HighlightFade)>,
}

#[derive(Clone, Copy)]
pub(crate) struct HighlightFade {
    foreground: Color,
    strength: f32,
}

impl HighlightFade {
    pub fn new(progress: f32, foreground: Color) -> Self {
        let remaining = 1.0 - progress;
        Self {
            foreground,
            strength: 0.22 * remaining * remaining,
        }
    }

    fn apply(self, style: Style) -> Style {
        let Some(colors) = style.colors else {
            return style;
        };
        style.with_colors(ColorPair::new(
            colors.fg,
            super::style::dim_foreground_color(self.foreground, colors.bg, 1.0 - self.strength),
        ))
    }
}

#[derive(Clone, Copy)]
pub(crate) struct TextSweep<'a> {
    cells: &'a [bool],
    head: f32,
    tail_width: f32,
    effect: SweepEffect,
}

#[derive(Clone, Copy)]
enum SweepEffect {
    Yank(ColorPair),
    Completion { ghost: Color, accent: Color },
}

impl<'a> TextSweep<'a> {
    pub fn yank(cells: &'a [bool], progress: f32, colors: ColorPair) -> Option<Self> {
        Self::new(cells, progress, SweepEffect::Yank(colors))
    }

    pub fn completion(cells: &'a [bool], progress: f32, style: &UiStyle) -> Option<Self> {
        Self::new(
            cells,
            progress,
            SweepEffect::Completion {
                ghost: style.completion_ghost.fg,
                accent: style.theme.light_blue,
            },
        )
    }

    fn new(cells: &'a [bool], progress: f32, effect: SweepEffect) -> Option<Self> {
        let start = cells.iter().position(|selected| *selected)?;
        let end = cells.iter().rposition(|selected| *selected)?;
        let width = (end - start + 1) as f32;
        let tail_width = (width * 0.45).max(6.0);
        Some(Self {
            cells,
            head: start as f32 - 1.0 + progress * (width + tail_width),
            tail_width,
            effect,
        })
    }

    fn apply(self, style: Style, range: std::ops::Range<usize>) -> Style {
        let Some(cell) = range
            .into_iter()
            .find(|cell| self.cells.get(*cell) == Some(&true))
        else {
            return style;
        };
        let distance = self.head - cell as f32;
        use super::style::dim_foreground_color as mix;
        match self.effect {
            SweepEffect::Completion { ghost, accent } => {
                let Some(base) = style.colors else {
                    return style;
                };
                // The edit is already in the buffer. Reveal its syntax colours behind a soft leading edge.
                let t = (distance / self.tail_width).clamp(0.0, 1.0);
                let muted = mix(base.fg, ghost, 0.72);
                let fg = if t < 0.4 {
                    mix(muted, accent, t / 0.4)
                } else {
                    mix(accent, base.fg, (t - 0.4) / 0.6)
                };
                style.with_colors(ColorPair::new(fg, base.bg))
            }
            SweepEffect::Yank(colors) => {
                let strength = (1.0 - distance / self.tail_width).clamp(0.0, 1.0)
                    * (distance + 1.0).clamp(0.0, 1.0);
                if strength == 0.0 {
                    return style;
                }
                let base = style.colors.unwrap_or(colors);
                style.with_colors(ColorPair::new(
                    mix(base.fg, colors.bg, strength),
                    mix(colors.fg, base.bg, 1.0 - strength),
                ))
            }
        }
    }
}

impl LineDecorations<'_> {
    pub fn apply(self, mut style: Style, range: std::ops::Range<usize>) -> Style {
        let overlaps = |cells: &[bool]| {
            cells
                .get(range.clone())
                .is_some_and(|cells| cells.iter().any(|selected| *selected))
        };
        if overlaps(self.search_cells) {
            style = self.search_style.format.apply_to(style);
        }
        if overlaps(self.current_cells) {
            style = self.current_style.format.apply_to(style);
        }
        if overlaps(self.error_cells) {
            style = self.error_style.overlay(style);
        }
        if let Some((column, blink)) = self.delimiter_blink
            && range.contains(&column)
        {
            style = blink.apply(style);
        }
        if let Some((cells, highlight)) = self.undo_redo_highlight
            && overlaps(cells)
        {
            style = highlight.apply(style);
        }
        if let Some(highlight) = self.text_sweep {
            style = highlight.apply(style, range);
        }
        if let Some(highlight) = self.jump_highlight {
            style = highlight.apply(style);
        }
        style
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DelimiterKind {
    Paren,
    Bracket,
    Brace,
    SingleQuote,
    DoubleQuote,
}

impl DelimiterKind {
    fn is_structural(self) -> bool {
        matches!(self, Self::Paren | Self::Bracket | Self::Brace)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct DelimiterPair {
    start: Pos,
    end: Pos,
    kind: DelimiterKind,
    guide_cell: Option<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct IndexedDelimiterPair {
    pair: DelimiterPair,
    start_char: usize,
    end_char: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct EnclosingRange {
    start_char: usize,
    end_char: usize,
    pair_idx: usize,
}

#[derive(Debug, Default, Clone)]
pub(crate) struct DelimiterAnalysis {
    source: TextBuffer,
    pairs: Vec<IndexedDelimiterPair>,
    endpoint_index: Vec<(usize, usize)>,
    enclosing_ranges: Vec<EnclosingRange>,
    scope_ranges: Vec<EnclosingRange>,
}

#[derive(Debug, Default)]
pub(crate) struct DelimiterPairCache {
    analysis: Option<DelimiterAnalysis>,
    stale: bool,
}

impl DelimiterPairCache {
    #[cfg(test)]
    pub(crate) fn get(&self) -> Option<&DelimiterAnalysis> {
        if self.has_fresh_analysis() {
            self.analysis.as_ref()
        } else {
            None
        }
    }

    pub(crate) fn get_for_display(&self) -> Option<&DelimiterAnalysis> {
        self.analysis.as_ref()
    }

    pub(crate) fn has_fresh_analysis(&self) -> bool {
        self.analysis.is_some() && !self.stale
    }

    pub(crate) fn install(&mut self, analysis: DelimiterAnalysis) {
        self.analysis = Some(analysis);
        self.stale = false;
    }

    pub(crate) fn mark_stale(&mut self) {
        if self.analysis.is_some() {
            self.stale = true;
        }
    }

    pub(crate) fn rebase(&mut self, buffer: &TextBuffer) {
        self.mark_stale();
        let Some(analysis) = self.analysis.as_mut() else {
            return;
        };
        let Some(change) = TextDiff::between(&analysis.source, buffer) else {
            return;
        };
        let old_end = change.start_char + change.deleted.chars().count();
        let new_end = change.start_char + change.inserted.chars().count();
        let map_endpoint = |position: usize| {
            if position < change.start_char {
                Some(position)
            } else if position >= old_end {
                Some(new_end + position - old_end)
            } else {
                None
            }
        };
        let old_end_pos = analysis.source.char_to_pos(old_end);
        let new_end_pos = buffer.char_to_pos(new_end);
        let map_pos = |position: Pos| {
            if position.line == old_end_pos.line {
                Pos::new(
                    new_end_pos.line,
                    new_end_pos.col + position.col - old_end_pos.col,
                )
            } else {
                Pos::new(
                    new_end_pos.line + position.line - old_end_pos.line,
                    position.col,
                )
            }
        };
        let mut rebuild = false;
        analysis.pairs.retain_mut(|indexed| {
            let Some(start) = map_endpoint(indexed.start_char) else {
                rebuild = true;
                return false;
            };
            let Some(end) = map_endpoint(indexed.end_char) else {
                rebuild = true;
                return false;
            };
            let was_multiline = indexed.pair.start.line < indexed.pair.end.line;
            // Inserting immediately before an opener changes which enclosing
            // pair owns the inserted text. Ordinary typing preserves nesting.
            rebuild |= change.start_char == indexed.start_char;
            if change.start_char <= indexed.end_char && old_end >= indexed.start_char {
                indexed.pair.guide_cell = None;
            }
            if indexed.start_char >= old_end {
                indexed.pair.start = map_pos(indexed.pair.start);
            }
            if indexed.end_char >= old_end {
                indexed.pair.end = map_pos(indexed.pair.end);
            }
            indexed.start_char = start;
            indexed.end_char = end;
            rebuild |= was_multiline != (indexed.pair.start.line < indexed.pair.end.line);
            true
        });
        if rebuild {
            analysis.rebuild_indexes();
        } else {
            for (position, _) in &mut analysis.endpoint_index {
                if *position >= old_end {
                    *position = new_end + *position - old_end;
                }
            }
            for ranges in [&mut analysis.enclosing_ranges, &mut analysis.scope_ranges] {
                for range in ranges {
                    if range.start_char > change.start_char {
                        range.start_char = new_end + range.start_char.saturating_sub(old_end);
                    }
                    if range.end_char >= change.start_char {
                        range.end_char = new_end + range.end_char.saturating_sub(old_end);
                    }
                }
            }
        }
        analysis.source = buffer.clone();
    }

    pub(crate) fn clear(&mut self) {
        self.analysis = None;
        self.stale = false;
    }

    #[cfg(test)]
    pub(crate) fn has_stale_analysis(&self) -> bool {
        self.analysis.is_some() && self.stale
    }
}

impl DelimiterAnalysis {
    fn rebuild_indexes(&mut self) {
        self.endpoint_index = delimiter_endpoint_index(&self.pairs);
        self.enclosing_ranges = delimiter_enclosing_ranges(&self.pairs, |_| true);
        self.scope_ranges = delimiter_enclosing_ranges(&self.pairs, |pair| {
            pair.kind.is_structural() && pair.start.line < pair.end.line
        });
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.pairs.len()
    }

    #[cfg(test)]
    pub(crate) fn is_empty(&self) -> bool {
        self.pairs.is_empty()
    }

    fn active_delimiter_pair(&self, buffer: &TextBuffer, cursor: Pos) -> Option<DelimiterPair> {
        let cursor = buffer.clamp_pos(cursor);
        let cursor_char = buffer.pos_to_char(cursor);

        if let Some(pair) = self.pair_at_endpoint(cursor_char, |_| true) {
            return Some(pair);
        }

        if cursor.col > 0
            && let Some(pair) = self.pair_at_endpoint(cursor_char - 1, |_| true)
        {
            return Some(pair);
        }

        self.pair_for_enclosing_range(cursor_char, &self.enclosing_ranges)
    }

    fn active_scope_pair(&self, buffer: &TextBuffer, cursor: Pos) -> Option<DelimiterPair> {
        let cursor = buffer.clamp_pos(cursor);
        let cursor_char = buffer.pos_to_char(cursor);
        let is_scope_pair =
            |pair: DelimiterPair| pair.kind.is_structural() && pair.start.line < pair.end.line;

        if let Some(pair) = self.pair_at_endpoint(cursor_char, is_scope_pair) {
            return Some(pair);
        }

        if cursor.col > 0
            && let Some(pair) = self.pair_at_endpoint(cursor_char - 1, is_scope_pair)
        {
            return Some(pair);
        }

        self.pair_for_enclosing_range(cursor_char, &self.scope_ranges)
    }

    fn scope_pair_for_syntax_scope(
        &self,
        buffer: &TextBuffer,
        scope: SyntaxScopePair,
    ) -> Option<DelimiterPair> {
        let start_char = buffer.pos_to_char(buffer.clamp_pos(scope.start));
        let end_char = buffer.pos_to_char(buffer.clamp_pos(scope.end));
        self.pairs_at_endpoint(start_char).find_map(|idx| {
            let pair = self.pairs.get(idx)?;
            let is_matching_scope = pair.end_char == end_char
                && pair.pair.kind.is_structural()
                && pair.pair.start.line < pair.pair.end.line;
            is_matching_scope.then_some(pair.pair)
        })
    }

    fn pair_within_syntax_scope(
        &self,
        buffer: &TextBuffer,
        pair: Option<DelimiterPair>,
        syntax_scope: Option<SyntaxScope>,
    ) -> Option<DelimiterPair> {
        pair.filter(|pair| {
            // Exclude header parameters, but retain later branches within the
            // construct: body.end may stop at the first branch's closing brace.
            syntax_scope
                .is_none_or(|scope| pair.start >= scope.body.start && pair.end < scope.extent.end)
        })
        .or_else(|| {
            syntax_scope.and_then(|scope| self.scope_pair_for_syntax_scope(buffer, scope.body))
        })
    }

    fn pairs_at_endpoint(&self, character: usize) -> impl Iterator<Item = usize> + '_ {
        let first = self
            .endpoint_index
            .partition_point(|&(position, _)| position < character);
        self.endpoint_index[first..]
            .iter()
            .take_while(move |&&(position, _)| position == character)
            .map(|&(_, index)| index)
    }

    fn pair_at_endpoint(
        &self,
        char_idx: usize,
        predicate: impl Fn(DelimiterPair) -> bool,
    ) -> Option<DelimiterPair> {
        self.pairs_at_endpoint(char_idx).find_map(|idx| {
            let pair = self.pairs.get(idx)?.pair;
            predicate(pair).then_some(pair)
        })
    }

    fn pair_for_enclosing_range(
        &self,
        cursor_char: usize,
        ranges: &[EnclosingRange],
    ) -> Option<DelimiterPair> {
        let idx = ranges
            .partition_point(|range| range.start_char <= cursor_char)
            .checked_sub(1)?;
        let range = ranges[idx];
        if cursor_char <= range.end_char {
            self.pairs.get(range.pair_idx).map(|indexed| indexed.pair)
        } else {
            None
        }
    }
}

pub(crate) fn compute_delimiter_analysis(buffer: &TextBuffer) -> DelimiterAnalysis {
    let pairs = delimiter_pairs(buffer)
        .into_iter()
        .map(|mut pair| {
            if pair.kind.is_structural() && pair.start.line < pair.end.line {
                pair.guide_cell = active_scope_guide_cell(buffer, pair);
            }
            IndexedDelimiterPair {
                start_char: buffer.pos_to_char(pair.start),
                end_char: buffer.pos_to_char(pair.end),
                pair,
            }
        })
        .collect::<Vec<_>>();
    let mut analysis = DelimiterAnalysis {
        source: buffer.clone(),
        pairs,
        ..DelimiterAnalysis::default()
    };
    analysis.rebuild_indexes();
    analysis
}

pub(crate) fn draw_indent_guides(
    window: &mut dyn Window,
    (row, col): (u16, u16),
    visible_xs: &[usize],
    occupied_cells: &[bool],
    style: &UiStyle,
    selected_cells: Option<(&[bool], Color)>,
    decorations: LineDecorations<'_>,
) -> minui::Result<()> {
    for &visible_x in visible_xs {
        if occupied_cells.get(visible_x).copied().unwrap_or(false) {
            continue;
        }
        let is_selected = selected_cells
            .and_then(|(cells, _)| cells.get(visible_x))
            .copied()
            .unwrap_or(false);
        let bg = if is_selected {
            selected_cells
                .map(|(_, bg)| bg)
                .unwrap_or(style.theme.selection_bg)
        } else {
            style.theme.bg
        };
        let color = TextStyle::new(style.theme.scope, bg);
        window.write_str_styled(
            row,
            col.saturating_add(visible_x as u16),
            "│",
            decorations.apply(color.into(), visible_x..visible_x + 1),
        )?;
    }

    Ok(())
}

pub(crate) fn active_scope_indent_guides(
    syntax_scope: Option<SyntaxScope>,
    buffer: &TextBuffer,
    cursor: Pos,
    (first_line, line_count): (usize, usize),
    scroll_x: usize,
    width_cells: usize,
    cached_delimiter_analysis: Option<&DelimiterAnalysis>,
) -> BTreeMap<usize, Vec<usize>> {
    let scope = cached_delimiter_analysis
        .and_then(|analysis| {
            analysis.pair_within_syntax_scope(
                buffer,
                analysis.active_scope_pair(buffer, cursor),
                syntax_scope,
            )
        })
        .or_else(|| {
            syntax_scope.map(|scope| DelimiterPair {
                start: scope.body.start,
                end: scope.body.end,
                kind: DelimiterKind::Brace,
                guide_cell: None,
            })
        });
    let Some(scope) = scope else {
        return BTreeMap::new();
    };
    let Some(guide_cell) = scope
        .guide_cell
        .or_else(|| active_scope_guide_cell(buffer, scope))
    else {
        return BTreeMap::new();
    };

    let visible = filter_visible_indent_guides(&[guide_cell], scroll_x, width_cells);
    if visible.is_empty() {
        return BTreeMap::new();
    }

    let mut guides = BTreeMap::new();
    let visible_xs = visible;
    let scope_start = scope.start.line.saturating_add(1).max(first_line);
    let scope_end = scope.end.line.min(first_line.saturating_add(line_count));
    for line_idx in scope_start..scope_end {
        guides.insert(line_idx, visible_xs.clone());
    }
    guides
}

fn active_scope_guide_cell(buffer: &TextBuffer, scope: DelimiterPair) -> Option<usize> {
    let opening_indent = leading_indent_cells(&buffer.line_string(scope.start.line));
    for line in scope.start.line.saturating_add(1)..scope.end.line {
        let source_line = buffer.line_string(line);
        if !source_line.trim().is_empty() && leading_indent_cells(&source_line) > opening_indent {
            return Some(opening_indent);
        }
    }
    None
}

fn leading_indent_cells(source_line: &str) -> usize {
    source_line
        .chars()
        .take_while(|ch| matches!(ch, ' ' | '\t'))
        .map(|ch| if ch == '\t' { crate::SOFT_TAB_WIDTH } else { 1 })
        .sum()
}

fn filter_visible_indent_guides(
    absolute_guides: &[usize],
    scroll_x: usize,
    width_cells: usize,
) -> Vec<usize> {
    absolute_guides
        .iter()
        .copied()
        .filter(|cell| *cell >= scroll_x)
        .map(|cell| cell.saturating_sub(scroll_x))
        .take_while(|visible_x| *visible_x < width_cells)
        .collect()
}

pub(crate) fn draw_delimiter_highlights(
    window: &mut dyn Window,
    viewport: LineViewport,
    source_line: &str,
    (delimiter_highlight_chars, decorations): (&[usize], LineDecorations<'_>),
    normal_color: TextStyle,
    style: &UiStyle,
    syntax_spans: Option<&[LineSyntaxSpan]>,
) -> minui::Result<()> {
    let LineViewport {
        row,
        column: col,
        scroll_x,
        width: width_cells,
    } = viewport;

    let visible = visible_delimiter_cells(
        source_line,
        scroll_x,
        width_cells,
        delimiter_highlight_chars,
    );
    if visible.is_empty() {
        return Ok(());
    }

    for cell in visible {
        let base_style = syntax_spans
            .map(|spans| {
                syntax_style_for_range(normal_color, style, spans, cell.start_byte, cell.end_byte)
            })
            .unwrap_or_else(|| normal_color.into());
        let colors = TextStyle::new(
            base_style.colors.unwrap_or(normal_color.colors()).fg,
            style.theme.scope,
        );
        let text_style = decorations.apply(
            base_style.with_colors(colors.colors()),
            cell.visible_x..cell.visible_x + cell_width(&cell.text, TabPolicy::Fixed(4)) as usize,
        );
        window.write_str_styled(
            row,
            col.saturating_add(cell.visible_x as u16),
            &cell.text,
            text_style,
        )?;
    }

    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct VisibleDelimiterCell {
    visible_x: usize,
    start_byte: usize,
    end_byte: usize,
    text: String,
}

fn visible_delimiter_cells(
    source_line: &str,
    scroll_x: usize,
    width_cells: usize,
    delimiter_highlight_chars: &[usize],
) -> Vec<VisibleDelimiterCell> {
    if width_cells == 0 || delimiter_highlight_chars.is_empty() || source_line.is_empty() {
        return Vec::new();
    }

    let mut out = Vec::new();
    let mut line_cells = 0usize;
    let mut char_idx = 0usize;
    let mut byte_idx = 0usize;

    for g in source_line.graphemes(true) {
        let g_width = cell_width(g, TabPolicy::Fixed(4)) as usize;
        let g_chars = g.chars().count();
        let g_bytes = g.len();
        let start_cell = line_cells;
        let end_cell = line_cells.saturating_add(g_width);
        let start_char = char_idx;
        let start_byte = byte_idx;
        let end_byte = byte_idx.saturating_add(g_bytes);

        line_cells = end_cell;
        char_idx = char_idx.saturating_add(g_chars);
        byte_idx = end_byte;

        if !delimiter_highlight_chars.contains(&start_char) {
            continue;
        }
        if end_cell <= scroll_x || start_cell < scroll_x {
            continue;
        }

        let visible_x = start_cell.saturating_sub(scroll_x);
        if visible_x.saturating_add(g_width) > width_cells {
            break;
        }

        let text = if g == "\t" {
            " ".repeat(g_width.max(1))
        } else {
            g.to_owned()
        };
        out.push(VisibleDelimiterCell {
            visible_x,
            start_byte,
            end_byte,
            text,
        });
    }

    out
}

pub(crate) fn active_delimiter_highlights(
    buffer: &TextBuffer,
    syntax_scope: Option<SyntaxScope>,
    cursor: Pos,
    first_line: usize,
    line_count: usize,
    delimiter_analysis: &DelimiterAnalysis,
) -> BTreeMap<usize, Vec<usize>> {
    let active_pair = delimiter_analysis.pair_within_syntax_scope(
        buffer,
        delimiter_analysis.active_delimiter_pair(buffer, cursor),
        syntax_scope,
    );
    let Some(active_pair) = active_pair else {
        return BTreeMap::new();
    };

    let mut highlights = BTreeMap::new();
    for pos in [active_pair.start, active_pair.end] {
        if pos.line >= first_line && pos.line < first_line.saturating_add(line_count) {
            highlights
                .entry(pos.line)
                .or_insert_with(Vec::new)
                .push(pos.col);
        }
    }
    highlights
}

fn delimiter_endpoint_index(pairs: &[IndexedDelimiterPair]) -> Vec<(usize, usize)> {
    let mut endpoints = Vec::with_capacity(pairs.len() * 2);
    for (index, pair) in pairs.iter().enumerate() {
        endpoints.push((pair.start_char, index));
        endpoints.push((pair.end_char, index));
    }
    endpoints.sort_unstable();
    endpoints
}

fn delimiter_enclosing_ranges(
    pairs: &[IndexedDelimiterPair],
    predicate: impl Fn(DelimiterPair) -> bool,
) -> Vec<EnclosingRange> {
    #[derive(Clone, Copy)]
    enum EventKind {
        Start,
        End,
    }

    #[derive(Clone, Copy)]
    struct Event {
        char_idx: usize,
        kind: EventKind,
        pair_idx: usize,
    }

    let mut events = Vec::new();
    for (pair_idx, indexed) in pairs.iter().enumerate() {
        if predicate(indexed.pair) {
            events.push(Event {
                char_idx: indexed.start_char,
                kind: EventKind::Start,
                pair_idx,
            });
            events.push(Event {
                char_idx: indexed.end_char,
                kind: EventKind::End,
                pair_idx,
            });
        }
    }
    events.sort_by_key(|event| {
        (
            event.char_idx,
            match event.kind {
                EventKind::End => 0usize,
                EventKind::Start => 1,
            },
        )
    });

    let mut ranges = Vec::new();
    let mut active = vec![false; pairs.len()];
    let mut innermost = BinaryHeap::<Reverse<(usize, usize)>>::new();
    let mut prev_char = None;
    let mut idx = 0;
    while idx < events.len() {
        let char_idx = events[idx].char_idx;
        if let Some(start_char) = prev_char
            && start_char <= char_idx
            && let Some(Reverse((_, pair_idx))) = innermost.peek().copied()
        {
            ranges.push(EnclosingRange {
                start_char,
                end_char: char_idx,
                pair_idx,
            });
        }

        while idx < events.len() && events[idx].char_idx == char_idx {
            match events[idx].kind {
                EventKind::Start => {
                    let pair_idx = events[idx].pair_idx;
                    active[pair_idx] = true;
                    innermost.push(Reverse((
                        pairs[pair_idx].end_char - pairs[pair_idx].start_char,
                        pair_idx,
                    )));
                }
                EventKind::End => active[events[idx].pair_idx] = false,
            }
            idx += 1;
        }

        while let Some(Reverse((_, pair_idx))) = innermost.peek().copied() {
            if active[pair_idx] {
                break;
            }
            innermost.pop();
        }
        prev_char = char_idx.checked_add(1);
    }

    ranges
}

fn delimiter_pairs(buffer: &TextBuffer) -> Vec<DelimiterPair> {
    let source = buffer.to_string();
    let mut pairs = Vec::new();
    let mut parens = Vec::new();
    let mut brackets = Vec::new();
    let mut braces = Vec::new();
    let mut single_quotes = Vec::new();
    let mut double_quotes = Vec::new();
    let mut prev_char: Option<char> = None;

    for (char_idx, ch) in source.chars().enumerate() {
        match ch {
            '(' => parens.push(char_idx),
            ')' => {
                if let Some(start) = parens.pop() {
                    pairs.push(DelimiterPair {
                        start: buffer.char_to_pos(start),
                        end: buffer.char_to_pos(char_idx),
                        kind: DelimiterKind::Paren,
                        guide_cell: None,
                    });
                }
            }
            '[' => brackets.push(char_idx),
            ']' => {
                if let Some(start) = brackets.pop() {
                    pairs.push(DelimiterPair {
                        start: buffer.char_to_pos(start),
                        end: buffer.char_to_pos(char_idx),
                        kind: DelimiterKind::Bracket,
                        guide_cell: None,
                    });
                }
            }
            '{' => braces.push(char_idx),
            '}' => {
                if let Some(start) = braces.pop() {
                    pairs.push(DelimiterPair {
                        start: buffer.char_to_pos(start),
                        end: buffer.char_to_pos(char_idx),
                        kind: DelimiterKind::Brace,
                        guide_cell: None,
                    });
                }
            }
            '\'' if !is_escaped(prev_char) => {
                if let Some(start) = single_quotes.pop() {
                    pairs.push(DelimiterPair {
                        start: buffer.char_to_pos(start),
                        end: buffer.char_to_pos(char_idx),
                        kind: DelimiterKind::SingleQuote,
                        guide_cell: None,
                    });
                } else {
                    single_quotes.push(char_idx);
                }
            }
            '"' if !is_escaped(prev_char) => {
                if let Some(start) = double_quotes.pop() {
                    pairs.push(DelimiterPair {
                        start: buffer.char_to_pos(start),
                        end: buffer.char_to_pos(char_idx),
                        kind: DelimiterKind::DoubleQuote,
                        guide_cell: None,
                    });
                } else {
                    double_quotes.push(char_idx);
                }
            }
            _ => {}
        }
        prev_char = Some(ch);
    }

    pairs
}

fn is_escaped(prev_char: Option<char>) -> bool {
    matches!(prev_char, Some('\\'))
}

#[cfg(test)]
mod tests {
    use redox_core::{Pos, TextBuffer};

    use crate::ui::syntax::{SyntaxScope, SyntaxScopePair};

    use super::{
        VisibleDelimiterCell, active_scope_guide_cell, active_scope_indent_guides,
        compute_delimiter_analysis, filter_visible_indent_guides, leading_indent_cells,
        visible_delimiter_cells,
    };

    #[test]
    fn highlights_pair_when_cursor_is_on_opening_delimiter() {
        let buffer = TextBuffer::from_text("(abc)");
        let analysis = compute_delimiter_analysis(&buffer);
        let pair = analysis.active_delimiter_pair(&buffer, Pos::new(0, 0));
        assert_eq!(
            pair.map(|pair| (pair.start, pair.end)),
            Some((Pos::new(0, 0), Pos::new(0, 4)))
        );
    }

    #[test]
    fn highlights_pair_when_cursor_is_on_closing_delimiter() {
        let buffer = TextBuffer::from_text("(abc)");
        let analysis = compute_delimiter_analysis(&buffer);
        let pair = analysis.active_delimiter_pair(&buffer, Pos::new(0, 4));
        assert_eq!(
            pair.map(|pair| (pair.start, pair.end)),
            Some((Pos::new(0, 0), Pos::new(0, 4)))
        );
    }

    #[test]
    fn highlights_nearest_surrounding_pair_when_cursor_is_inside_nested_pairs() {
        let buffer = TextBuffer::from_text("(\"  \")");
        let analysis = compute_delimiter_analysis(&buffer);
        let pair = analysis.active_delimiter_pair(&buffer, Pos::new(0, 3));
        assert_eq!(
            pair.map(|pair| (pair.start, pair.end)),
            Some((Pos::new(0, 1), Pos::new(0, 4)))
        );
    }

    #[test]
    fn cursor_after_delimiter_still_counts_as_on_it() {
        let buffer = TextBuffer::from_text("\"x\"");
        let analysis = compute_delimiter_analysis(&buffer);
        let pair = analysis.active_delimiter_pair(&buffer, Pos::new(0, 1));
        assert_eq!(
            pair.map(|pair| (pair.start, pair.end)),
            Some((Pos::new(0, 0), Pos::new(0, 2)))
        );
    }

    #[test]
    fn visible_delimiter_cells_map_to_the_expected_columns() {
        assert_eq!(
            visible_delimiter_cells("    if {", 0, 20, &[7]),
            vec![VisibleDelimiterCell {
                visible_x: 7,
                start_byte: 7,
                end_byte: 8,
                text: "{".to_string(),
            }]
        );
        assert_eq!(
            visible_delimiter_cells("    }", 0, 20, &[4]),
            vec![VisibleDelimiterCell {
                visible_x: 4,
                start_byte: 4,
                end_byte: 5,
                text: "}".to_string(),
            }]
        );
    }

    #[test]
    fn scope_guides_follow_actual_indentation_columns() {
        assert_eq!(leading_indent_cells("\t\tfoo()"), 8);
        for width in [2, 3, 4, 8] {
            let indent = " ".repeat(width);
            let buffer = TextBuffer::from_text(&format!(
                "if outer {{\n{indent}if inner {{\n{indent}{indent}call();\n{indent}}}\n}}\n"
            ));
            let analysis = compute_delimiter_analysis(&buffer);
            let scope = analysis
                .active_scope_pair(&buffer, Pos::new(2, width * 2))
                .unwrap();
            assert_eq!(scope.guide_cell, Some(width));
            assert_eq!(active_scope_guide_cell(&buffer, scope), Some(width));
        }
    }

    #[test]
    fn active_scope_uses_structural_pair_outside_same_line_quotes() {
        let buffer = TextBuffer::from_text("{\n\tprintln(\"hi\");\n}\n");
        let analysis = compute_delimiter_analysis(&buffer);
        let scope = analysis.active_scope_pair(&buffer, Pos::new(1, 11));
        assert_eq!(
            scope.map(|pair| (pair.start, pair.end)),
            Some((Pos::new(0, 0), Pos::new(2, 0)))
        );
    }

    #[test]
    fn active_scope_guide_cell_uses_the_inner_indent_column() {
        let buffer = TextBuffer::from_text("if foo {\n\tif bar {\n\t\tbaz();\n\t}\n}\n");
        let analysis = compute_delimiter_analysis(&buffer);
        let scope = analysis
            .active_scope_pair(&buffer, Pos::new(2, 2))
            .expect("scope");
        assert_eq!(active_scope_guide_cell(&buffer, scope), Some(4));
    }

    #[test]
    fn active_scope_guides_use_tree_sitter_scope_without_delimiter_scan() {
        let buffer = TextBuffer::from_text("{\n    answer();\n}\n");
        let body = SyntaxScopePair {
            start: Pos::new(0, 0),
            end: Pos::new(2, 0),
        };
        let guides = active_scope_indent_guides(
            Some(SyntaxScope { extent: body, body }),
            &buffer,
            Pos::new(1, 4),
            (0, 3),
            0,
            20,
            None,
        );
        assert_eq!(guides.get(&1), Some(&vec![0]));
    }

    #[test]
    fn active_scope_guides_include_exclusive_tree_sitter_scope_end() {
        let buffer = TextBuffer::from_text("while True:\n    try:\n        answer()\n");
        let body = SyntaxScopePair {
            start: Pos::new(0, 0),
            end: Pos::new(3, 0),
        };
        let guides = active_scope_indent_guides(
            Some(SyntaxScope { extent: body, body }),
            &buffer,
            Pos::new(2, 8),
            (0, 3),
            0,
            20,
            None,
        );

        assert_eq!(guides.get(&1), Some(&vec![0]));
        assert_eq!(guides.get(&2), Some(&vec![0]));
    }

    #[test]
    fn active_scope_guides_reuse_cached_tree_sitter_scope_guide_cell() {
        let buffer =
            TextBuffer::from_text("fn main() {\n    if ready {\n        go();\n    }\n}\n");
        let analysis = compute_delimiter_analysis(&buffer);
        let scope = analysis
            .scope_pair_for_syntax_scope(
                &buffer,
                SyntaxScopePair {
                    start: Pos::new(1, 13),
                    end: Pos::new(3, 4),
                },
            )
            .expect("scope");

        assert_eq!(scope.guide_cell, Some(4));

        let body = SyntaxScopePair {
            start: Pos::new(1, 13),
            end: Pos::new(3, 4),
        };
        let guides = active_scope_indent_guides(
            Some(SyntaxScope { extent: body, body }),
            &buffer,
            Pos::new(2, 8),
            (0, 5),
            0,
            20,
            Some(&analysis),
        );
        assert_eq!(guides.get(&2), Some(&vec![4]));
    }

    #[test]
    fn visible_indent_guides_filter_by_scroll() {
        assert_eq!(
            filter_visible_indent_guides(&[0, 4, 8], 0, 20),
            vec![0, 4, 8]
        );
        assert_eq!(filter_visible_indent_guides(&[0, 4, 8], 2, 20), vec![2, 6]);
    }
}
