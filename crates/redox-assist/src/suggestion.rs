//! A suggestion on screen, and the cache of recent ones.

use std::collections::VecDeque;

use redox_core::Pos;

/// Text proposed for insertion at `anchor`, perhaps replacing a few
/// characters just before it (see [`Suggestion::replaced`]).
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
        }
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

    /// Consumes `typed` if it is the suggestion's next character.
    ///
    /// A newline always diverges: auto-indent makes the text after it
    /// unpredictable. So does any typing while characters before the cursor
    /// are to be replaced: typing keeps them.
    pub fn type_through(&mut self, typed: char) -> TypeThrough {
        match self.text.chars().next() {
            Some(next) if next == typed && typed != '\n' && self.replaced == 0 => {
                self.text.drain(..next.len_utf8());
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

    fn take(&mut self, end: usize) -> String {
        self.anchor.col = self.anchor.col.saturating_sub(self.replaced);
        self.replaced = 0;
        let taken: String = self.text.drain(..end).collect();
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
    fn replaced_spaces_go_with_the_first_accept_and_stop_type_through() {
        let mut suggestion = Suggestion::new(1, 1, Pos::new(0, 10), "42;".to_string()).replacing(2);
        assert_eq!(suggestion.clone().type_through('4'), TypeThrough::Diverged);
        assert_eq!(suggestion.replaced(), 2);
        assert_eq!(suggestion.take_word(), "42");
        assert_eq!(suggestion.replaced(), 0);
        assert_eq!(
            suggestion.anchor,
            Pos::new(0, 10),
            "8, then the two characters taken"
        );
        assert_eq!(suggestion.type_through(';'), TypeThrough::Finished);
    }

    fn suggestion(text: &str) -> Suggestion {
        Suggestion::new(1, 7, Pos::new(3, 4), text.to_string())
    }

    #[test]
    fn typing_the_predicted_text_keeps_the_suggestion() {
        let mut s = suggestion("ab");
        assert_eq!(s.type_through('a'), TypeThrough::Matched);
        assert_eq!(s.text(), "b");
        assert_eq!(s.anchor, Pos::new(3, 5));
        assert_eq!(s.type_through('b'), TypeThrough::Finished);
        assert!(s.is_empty());

        let mut s = suggestion("ab");
        assert_eq!(s.type_through('x'), TypeThrough::Diverged);
        assert_eq!(s.text(), "ab");

        let mut s = suggestion("\nx");
        assert_eq!(s.type_through('\n'), TypeThrough::Diverged);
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
