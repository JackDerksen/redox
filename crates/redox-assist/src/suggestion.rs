//! A suggestion on screen, and the cache of recent ones.

use std::collections::VecDeque;

use redox_core::Pos;

/// Text proposed for insertion at `anchor`, perhaps replacing a few
/// characters just before it (see [`Suggestion::replaced`]) and typing over
/// closing brackets just after it (see [`Suggestion::consumed`]).
///
/// `buffer_key`, `version` and `anchor` say where it applies. The frontend
/// updates `version` after its own edits (typing through, partial accepts),
/// and drops the suggestion on any other change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Suggestion {
    pub buffer_key: u64,
    pub version: u64,
    pub anchor: Pos,
    text: String,
    replaced: usize,
    /// Byte offsets in `text` of closing brackets that type over the ones
    /// after `anchor`, in order.
    over: Vec<usize>,
}

/// What typing one character did to a suggestion.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TypeThrough {
    /// The character was the suggestion's next one; the rest still applies.
    Matched,
    /// The character was the suggestion's last one.
    Finished,
    /// The character differs; drop the suggestion.
    Diverged,
}

impl Suggestion {
    pub fn new(buffer_key: u64, version: u64, anchor: Pos, text: String) -> Self {
        Self {
            buffer_key,
            version,
            anchor,
            text,
            replaced: 0,
            over: Vec::new(),
        }
    }

    /// The same suggestion, its closing brackets at byte offsets `over` of
    /// its text typing over the closing brackets just after `anchor`, the
    /// first over the first, and so on.
    pub fn typing_over(self, over: Vec<usize>) -> Self {
        Self { over, ..self }
    }

    /// How many closing brackets just after the cursor the rest of the
    /// suggestion types over. An accept that takes one of the suggestion's
    /// own brackets among them deletes the one in the buffer.
    pub fn consumed(&self) -> usize {
        self.over.len()
    }

    /// Whether the suggestion's next character types over the bracket after
    /// the cursor.
    pub fn next_types_over(&self) -> bool {
        self.over.first() == Some(&0)
    }

    /// The same suggestion, replacing the `replaced` characters before
    /// `anchor` on its line.
    pub fn replacing(self, replaced: usize) -> Self {
        Self { replaced, ..self }
    }

    /// How many characters just before `anchor`, on its line, accepting
    /// deletes before inserting: loose spaces where the model chose other
    /// spacing. The first accept, whole or partial, takes them.
    pub fn replaced(&self) -> usize {
        self.replaced
    }

    /// The text still to insert.
    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    /// The part shown inline after the cursor.
    pub fn first_line(&self) -> &str {
        self.text.split('\n').next().unwrap_or_default()
    }

    pub fn line_count(&self) -> usize {
        self.text.split('\n').count()
    }

    /// Whether the suggestion applies to this buffer state and cursor.
    pub fn applies_at(&self, buffer_key: u64, version: u64, cursor: Pos) -> bool {
        self.buffer_key == buffer_key && self.version == version && self.anchor == cursor
    }

    /// Consumes `typed` if it is the suggestion's next character. `over`
    /// says the editor moved over the closing bracket after the cursor
    /// instead of inserting `typed`, which follows the suggestion only where
    /// it types over that bracket.
    ///
    /// A newline always diverges: auto-indent makes the text after it
    /// unpredictable. So does any typing while characters before the cursor
    /// are to be replaced: typing keeps them.
    pub fn type_through(&mut self, typed: char, over: bool) -> TypeThrough {
        match self.text.chars().next() {
            Some(next)
                if next == typed
                    && typed != '\n'
                    && self.replaced == 0
                    && over == self.next_types_over() =>
            {
                self.drop_front(next.len_utf8());
                self.anchor.col += 1;
                if self.text.is_empty() {
                    TypeThrough::Finished
                } else {
                    TypeThrough::Matched
                }
            }
            _ => TypeThrough::Diverged,
        }
    }

    /// Takes the whole suggestion.
    pub fn take_all(&mut self) -> String {
        self.take(self.text.len())
    }

    /// Takes leading whitespace, then one word or one run of punctuation.
    pub fn take_word(&mut self) -> String {
        self.take(word_end(&self.text))
    }

    /// Takes the rest of the current line, or a line break and the next line.
    pub fn take_line(&mut self) -> String {
        self.take(line_end(&self.text))
    }

    /// Consumes `open` if it is the suggestion's next character, when the
    /// editor typed it with its closing bracket `close` after the cursor.
    /// That bracket then stands for the one in the suggestion that closes
    /// `open`, even when it closes on a later line.
    pub fn type_pair(&mut self, open: char, close: char) -> TypeThrough {
        if !self.text.starts_with(open) || self.replaced > 0 || self.next_types_over() {
            return TypeThrough::Diverged;
        }
        let rest = &self.text[open.len_utf8()..];
        let Some(closing) = closing_bracket(rest).filter(|&at| rest[at..].starts_with(close))
        else {
            return TypeThrough::Diverged;
        };
        self.drop_front(open.len_utf8());
        self.over.insert(0, closing);
        self.anchor.col += 1;
        TypeThrough::Matched
    }

    /// Drops the first `end` bytes of the text, and the brackets among them
    /// that type over others.
    fn drop_front(&mut self, end: usize) -> String {
        self.over.retain(|&offset| offset >= end);
        for offset in &mut self.over {
            *offset -= end;
        }
        self.text.drain(..end).collect()
    }

    fn take(&mut self, end: usize) -> String {
        self.anchor.col = self.anchor.col.saturating_sub(self.replaced);
        self.replaced = 0;
        let taken = self.drop_front(end);
        for c in taken.chars() {
            if c == '\n' {
                self.anchor.line += 1;
                self.anchor.col = 0;
            } else {
                self.anchor.col += 1;
            }
        }
        taken
    }
}

/// Where `text` closes a bracket opened before it.
fn closing_bracket(text: &str) -> Option<usize> {
    crate::postprocess::unopened_closers(text)
        .into_iter()
        .next()
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn word_end(text: &str) -> usize {
    let mut chars = text.char_indices().peekable();
    let mut end = 0;
    while let Some(&(index, c)) = chars.peek() {
        if !c.is_whitespace() {
            break;
        }
        end = index + c.len_utf8();
        chars.next();
    }
    let Some(&(_, first)) = chars.peek() else {
        return end;
    };
    let word = is_word_char(first);
    for (index, c) in chars {
        if c.is_whitespace() || is_word_char(c) != word {
            break;
        }
        end = index + c.len_utf8();
    }
    end
}

fn line_end(text: &str) -> usize {
    let start = usize::from(text.starts_with('\n'));
    text[start..]
        .find('\n')
        .map_or(text.len(), |index| start + index)
}

/// Recent suggestions by [`cache_key`](crate::context::cache_key), so
/// backspacing to a spot already seen costs no request.
#[derive(Debug, Clone)]
pub struct SuggestionCache {
    capacity: usize,
    entries: VecDeque<(u64, String)>,
}

impl SuggestionCache {
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity,
            entries: VecDeque::with_capacity(capacity),
        }
    }

    pub fn get(&mut self, key: u64) -> Option<String> {
        let index = self.entries.iter().position(|(entry, _)| *entry == key)?;
        let entry = self.entries.remove(index)?;
        let text = entry.1.clone();
        self.entries.push_back(entry);
        Some(text)
    }

    pub fn insert(&mut self, key: u64, text: String) {
        if self.capacity == 0 {
            return;
        }
        self.entries.retain(|(entry, _)| *entry != key);
        self.entries.push_back((key, text));
        while self.entries.len() > self.capacity {
            self.entries.pop_front();
        }
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn brackets_typed_over_go_with_the_part_that_holds_them() {
        // `func (l|)`: the suggestion's `)` types over the one after the cursor.
        let mut s = Suggestion::new(1, 1, Pos::new(0, 7), "s *T) String() {".to_string())
            .typing_over(vec![4]);
        assert_eq!(s.consumed(), 1);
        assert_eq!(s.take_word(), "s");
        assert_eq!(s.type_through(' ', false), TypeThrough::Matched);
        assert_eq!(s.take_word(), "*");
        assert_eq!(s.consumed(), 1, "the bracket is still ahead");
        assert_eq!(s.take_word(), "T");
        assert!(s.next_types_over());
        assert_eq!(
            s.type_through(')', false),
            TypeThrough::Diverged,
            "inserting a second bracket is not the suggestion"
        );
        assert_eq!(s.type_through(')', true), TypeThrough::Matched);
        assert_eq!(s.consumed(), 0);
        assert_eq!(s.take_all(), " String() {");
    }

    #[test]
    fn typing_an_auto_paired_bracket_keeps_the_suggestion() {
        // `func |` then `(`: the editor inserts `()`.
        let text = "(p *Program) String() string {\n\treturn \"\"\n}";
        let mut s = Suggestion::new(1, 1, Pos::new(0, 5), text.to_string());
        assert_eq!(s.type_pair('(', ')'), TypeThrough::Matched);
        assert_eq!(s.anchor, Pos::new(0, 6));
        assert_eq!(s.consumed(), 1);
        assert_eq!(s.take_line(), "p *Program) String() string {");
        assert_eq!(s.consumed(), 0);

        // Inner pairs come before the brackets already typed over.
        let mut s =
            Suggestion::new(1, 1, Pos::new(0, 4), "(x), y)".to_string()).typing_over(vec![6]);
        assert_eq!(s.type_pair('(', ')'), TypeThrough::Matched);
        assert_eq!(s.consumed(), 2);
        assert_eq!(s.type_through('x', false), TypeThrough::Matched);
        assert_eq!(s.type_through(')', true), TypeThrough::Matched);
        assert_eq!(s.consumed(), 1);

        // A literal ')' does not close the pair the editor inserted.
        let mut s = suggestion(r#"(")", arg);"#);
        assert_eq!(s.type_pair('(', ')'), TypeThrough::Matched);
        assert_eq!(s.take_word(), r#"")","#);
        assert_eq!(s.consumed(), 1);
        assert_eq!(s.take_word(), " arg");
        assert!(s.next_types_over());

        // Accepting just the body leaves the editor's closer in place.
        let mut s = suggestion("{\n    work();\n}");
        assert_eq!(s.type_pair('{', '}'), TypeThrough::Matched);
        assert_eq!(s.take_line(), "\n    work();");
        assert_eq!(s.consumed(), 1);
        assert_eq!(s.take_line(), "\n}");
        assert_eq!(s.consumed(), 0);

        let mut s = suggestion("{\n    work();");
        assert_eq!(s.type_pair('{', '}'), TypeThrough::Diverged);
        let mut s = Suggestion::new(1, 1, Pos::new(0, 0), "(a]".to_string());
        assert_eq!(s.type_pair('(', ')'), TypeThrough::Diverged);
    }

    #[test]
    fn replaced_spaces_go_with_the_first_accept_and_stop_type_through() {
        let mut suggestion = Suggestion::new(1, 1, Pos::new(0, 10), "42;".to_string()).replacing(2);
        assert_eq!(
            suggestion.clone().type_through('4', false),
            TypeThrough::Diverged
        );
        assert_eq!(suggestion.replaced(), 2);
        assert_eq!(suggestion.take_word(), "42");
        assert_eq!(suggestion.replaced(), 0);
        assert_eq!(
            suggestion.anchor,
            Pos::new(0, 10),
            "8, then the two characters taken"
        );
        assert_eq!(suggestion.type_through(';', false), TypeThrough::Finished);
    }

    fn suggestion(text: &str) -> Suggestion {
        Suggestion::new(1, 7, Pos::new(3, 4), text.to_string())
    }

    #[test]
    fn typing_the_predicted_text_keeps_the_suggestion() {
        let mut s = suggestion("ab");
        assert_eq!(s.type_through('a', false), TypeThrough::Matched);
        assert_eq!(s.text(), "b");
        assert_eq!(s.anchor, Pos::new(3, 5));
        assert_eq!(s.type_through('b', false), TypeThrough::Finished);
        assert!(s.is_empty());

        let mut s = suggestion("ab");
        assert_eq!(s.type_through('x', false), TypeThrough::Diverged);
        assert_eq!(s.text(), "ab");

        let mut s = suggestion("\nx");
        assert_eq!(s.type_through('\n', false), TypeThrough::Diverged);
    }

    #[test]
    fn accept_word_takes_one_word_or_punctuation_run() {
        let mut s = suggestion("  foo_bar(baz) + 1");
        assert_eq!(s.take_word(), "  foo_bar");
        assert_eq!(s.take_word(), "(");
        assert_eq!(s.take_word(), "baz");
        assert_eq!(s.take_word(), ")");
        assert_eq!(s.take_word(), " +");
        assert_eq!(s.take_word(), " 1");
        assert!(s.is_empty());
        assert_eq!(s.anchor, Pos::new(3, 22));
    }

    #[test]
    fn accept_word_crosses_a_line_break() {
        let mut s = suggestion("\n    next()");
        assert_eq!(s.take_word(), "\n    next");
        assert_eq!(s.anchor, Pos::new(4, 8));
    }

    #[test]
    fn accept_line_goes_one_line_at_a_time() {
        let mut s = suggestion("a();\n    b();\n    c();");
        assert_eq!(s.take_line(), "a();");
        assert_eq!(s.take_line(), "\n    b();");
        assert_eq!(s.anchor, Pos::new(4, 8));
        assert_eq!(s.take_all(), "\n    c();");
        assert_eq!(s.anchor, Pos::new(5, 8));
    }

    #[test]
    fn first_line_and_line_count() {
        let s = suggestion("a\nb\nc");
        assert_eq!(s.first_line(), "a");
        assert_eq!(s.line_count(), 3);
        assert!(s.applies_at(1, 7, Pos::new(3, 4)));
        assert!(!s.applies_at(1, 8, Pos::new(3, 4)));
    }

    #[test]
    fn cache_evicts_least_recently_used() {
        let mut cache = SuggestionCache::new(2);
        cache.insert(1, "one".into());
        cache.insert(2, "two".into());
        assert_eq!(cache.get(1).as_deref(), Some("one"));
        cache.insert(3, "three".into());
        assert_eq!(cache.get(2), None);
        assert_eq!(cache.get(1).as_deref(), Some("one"));
        assert_eq!(cache.get(3).as_deref(), Some("three"));
    }
}
