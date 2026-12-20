//! Code from elsewhere in the project, sent as extra context.
//!
//! The ring holds chunks of code you've recently been near: files you left,
//! code you yanked or saved. It is the same idea as llama.vim's ring buffer
//! and Copilot's "neighbouring tabs". Its order only changes when a chunk is
//! added, so between additions every request starts with the same text and
//! the server reuses its cached prompt.

use std::collections::{HashSet, VecDeque};
use std::hash::{DefaultHasher, Hash, Hasher};

use redox_core::TextBuffer;
use serde::Serialize;

use crate::context::{ContextLimits, clipped_line};

/// A piece of another file. Serializes as llama-server's `input_extra` item.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ExtraChunk {
    pub filename: String,
    pub text: String,
}

/// Chunks at least this similar (Jaccard over their lines) replace each other.
const SIMILAR: f32 = 0.9;
/// Chunks with fewer non-blank lines aren't worth the tokens.
const MIN_CODE_LINES: usize = 3;

#[derive(Debug, Clone)]
pub struct ChunkRing {
    capacity: usize,
    chunk_lines: usize,
    entries: VecDeque<Entry>,
}

#[derive(Debug, Clone)]
struct Entry {
    chunk: ExtraChunk,
    lines: HashSet<u64>,
}

impl ChunkRing {
    pub fn new(capacity: usize, chunk_lines: usize) -> Self {
        Self {
            capacity,
            chunk_lines: chunk_lines.max(1),
            entries: VecDeque::with_capacity(capacity),
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Remembers the lines of `buffer` around `line`. Returns whether the
    /// ring changed.
    pub fn observe(&mut self, filename: &str, buffer: &TextBuffer, line: usize) -> bool {
        let line_count = buffer.len_lines();
        if self.capacity == 0 || line_count == 0 {
            return false;
        }
        let start = line
            .min(line_count - 1)
            .saturating_sub(self.chunk_lines / 2);
        let end = start.saturating_add(self.chunk_lines).min(line_count);
        let limit = ContextLimits::default().max_line_chars;
        let mut text = String::new();
        for index in start..end {
            if index > start {
                text.push('\n');
            }
            text.extend(clipped_line(buffer, index, limit).chunks());
        }
        self.push(ExtraChunk {
            filename: filename.to_string(),
            text,
        })
    }

    /// Adds a chunk, replacing any that are nearly the same and evicting the
    /// oldest past capacity. Returns whether the ring changed.
    pub fn push(&mut self, chunk: ExtraChunk) -> bool {
        if self.capacity == 0 {
            return false;
        }
        let lines = line_hashes(&chunk.text);
        if lines.len() < MIN_CODE_LINES {
            return false;
        }
        // Already here: keep its place, so the prompt doesn't change.
        if self.entries.iter().any(|entry| entry.chunk == chunk) {
            return false;
        }
        self.entries
            .retain(|entry| jaccard(&entry.lines, &lines) < SIMILAR);
        self.entries.push_back(Entry { chunk, lines });
        while self.entries.len() > self.capacity {
            self.entries.pop_front();
        }
        true
    }

    /// The chunks, oldest first.
    pub fn chunks(&self) -> Vec<ExtraChunk> {
        self.entries
            .iter()
            .map(|entry| entry.chunk.clone())
            .collect()
    }

    /// Drops every chunk from `filename`, say when it becomes excluded.
    pub fn forget_file(&mut self, filename: &str) {
        self.entries
            .retain(|entry| entry.chunk.filename != filename);
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }
}

fn line_hashes(text: &str) -> HashSet<u64> {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(|line| {
            let mut hasher = DefaultHasher::new();
            line.hash(&mut hasher);
            hasher.finish()
        })
        .collect()
}

fn jaccard(a: &HashSet<u64>, b: &HashSet<u64>) -> f32 {
    let union = a.union(b).count();
    if union == 0 {
        return 1.0;
    }
    a.intersection(b).count() as f32 / union as f32
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chunk(filename: &str, lines: &[&str]) -> ExtraChunk {
        ExtraChunk {
            filename: filename.to_string(),
            text: lines.join("\n"),
        }
    }

    #[test]
    fn keeps_the_newest_chunks_in_order() {
        let mut ring = ChunkRing::new(2, 8);
        assert!(ring.push(chunk("a.rs", &["a1", "a2", "a3"])));
        assert!(ring.push(chunk("b.rs", &["b1", "b2", "b3"])));
        assert!(ring.push(chunk("c.rs", &["c1", "c2", "c3"])));
        let names: Vec<_> = ring.chunks().into_iter().map(|c| c.filename).collect();
        assert_eq!(names, ["b.rs", "c.rs"]);
    }

    #[test]
    fn an_identical_chunk_keeps_its_place() {
        let mut ring = ChunkRing::new(4, 8);
        ring.push(chunk("a.rs", &["a1", "a2", "a3"]));
        ring.push(chunk("b.rs", &["b1", "b2", "b3"]));
        assert!(!ring.push(chunk("a.rs", &["a1", "a2", "a3"])));
        let names: Vec<_> = ring.chunks().into_iter().map(|c| c.filename).collect();
        assert_eq!(names, ["a.rs", "b.rs"]);
    }

    #[test]
    fn a_near_duplicate_replaces_the_old_chunk() {
        let mut ring = ChunkRing::new(4, 8);
        let old: Vec<String> = (0..20).map(|i| format!("line {i}")).collect();
        let mut new = old.clone();
        new[19] = "line 19 edited".to_string();
        fn as_refs(lines: &[String]) -> Vec<&str> {
            lines.iter().map(String::as_str).collect()
        }
        ring.push(chunk("a.rs", &as_refs(&old)));
        ring.push(chunk("b.rs", &["b1", "b2", "b3"]));
        assert!(ring.push(chunk("a.rs", &as_refs(&new))));
        let chunks = ring.chunks();
        assert_eq!(chunks.len(), 2);
        assert_eq!(chunks[1].text, new.join("\n"));
    }

    #[test]
    fn skips_chunks_with_too_little_code() {
        let mut ring = ChunkRing::new(4, 8);
        assert!(!ring.push(chunk("a.rs", &["", "}", "   ", "}"])));
        assert!(ring.is_empty());
    }

    #[test]
    fn observe_takes_lines_around_the_cursor() {
        let text: Vec<String> = (0..100).map(|i| format!("line {i}")).collect();
        let buffer = TextBuffer::from(text.join("\n").as_str());
        let mut ring = ChunkRing::new(4, 4);
        assert!(ring.observe("a.rs", &buffer, 50));
        assert_eq!(ring.chunks()[0].text, "line 48\nline 49\nline 50\nline 51");

        let mut ring = ChunkRing::new(4, 4);
        ring.observe("a.rs", &buffer, 0);
        assert_eq!(ring.chunks()[0].text, "line 0\nline 1\nline 2\nline 3");
    }

    #[test]
    fn observed_context_clips_long_lines_before_copying() {
        let mut ring = ChunkRing::new(1, 4);
        let buffer = TextBuffer::from_text(&format!("one\ntwo\n{}", "é".repeat(10000)));
        assert!(ring.observe("a.rs", &buffer, 1));
        assert_eq!(
            ring.chunks()[0]
                .text
                .lines()
                .last()
                .unwrap()
                .chars()
                .count(),
            1024
        );
    }

    #[test]
    fn forget_file_drops_its_chunks() {
        let mut ring = ChunkRing::new(4, 8);
        ring.push(chunk("a.rs", &["a1", "a2", "a3"]));
        ring.push(chunk("b.rs", &["b1", "b2", "b3"]));
        ring.forget_file("a.rs");
        assert_eq!(ring.len(), 1);
    }
}
