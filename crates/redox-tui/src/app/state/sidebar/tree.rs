//! The sidebar's text and the tree shape read back from it.
//!
//! Each line is one entry: two spaces of indentation per level, then its name,
//! with a trailing `/` for a directory. Nesting comes from indentation alone, so
//! the drawn tree follows the text while it is being edited.

use std::path::{Path, PathBuf};

/// Indentation for one level of the tree.
pub(crate) const INDENT: &str = "  ";

/// Glyphs drawn in a line's indentation.
pub(crate) const GUIDE_THROUGH: char = '│';
pub(crate) const GUIDE_LAST: char = '└';

/// One line of the sidebar, as the text currently reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ShapeLine {
    /// Leading whitespace, in characters; the name starts here.
    pub(crate) indent: usize,
    /// 0 for entries directly inside the root.
    pub(crate) depth: usize,
    /// The nearest entry above with less indentation, which contains this one.
    pub(crate) parent: Option<usize>,
    /// The name without indentation or a trailing `/`; empty on a blank line.
    pub(crate) name: String,
    pub(crate) is_dir: bool,
    pub(crate) blank: bool,
    pub(crate) has_children: bool,
    /// No later entry shares this one's parent.
    pub(crate) is_last: bool,
    /// Guide glyphs, each at a column inside the indentation.
    pub(crate) guides: Vec<(usize, char)>,
    /// Where the entry lives once the text is written.
    pub(crate) path: PathBuf,
}

impl ShapeLine {
    pub(crate) fn hidden(&self) -> bool {
        self.name.starts_with('.')
    }

    /// Cells for the icon and the space after it, between the indentation
    /// and the name. Without icons only directories keep one, for their
    /// arrow, so a file's name sits right after its guide.
    pub(crate) fn glyph_cells(&self, icons: bool) -> usize {
        if icons || self.is_dir { 2 } else { 0 }
    }
}

/// Reads the tree shape from the sidebar text.
pub(crate) fn parse_shape(text: &str, root: &Path) -> Vec<ShapeLine> {
    let mut lines: Vec<ShapeLine> = text
        .split('\n')
        .map(|raw| {
            let raw = raw.strip_suffix('\r').unwrap_or(raw);
            let indent = raw
                .chars()
                .take_while(|character| *character == ' ' || *character == '\t')
                .count();
            let rest: String = raw.chars().skip(indent).collect();
            let rest = rest.trim_end();
            let is_dir = rest.ends_with('/');
            let name = rest.trim_end_matches('/').to_string();
            ShapeLine {
                indent,
                depth: 0,
                parent: None,
                blank: rest.is_empty(),
                name,
                is_dir,
                has_children: false,
                is_last: true,
                guides: Vec::new(),
                path: PathBuf::new(),
            }
        })
        .collect();

    let mut stack: Vec<usize> = Vec::new();
    for index in 0..lines.len() {
        let indent = lines[index].indent;
        if lines[index].blank {
            // A blank line nests like an entry would, without closing anything.
            let kept = stack
                .iter()
                .rposition(|open| lines[*open].indent < indent)
                .map_or(0, |position| position + 1);
            lines[index].parent = kept.checked_sub(1).map(|position| stack[position]);
            lines[index].depth = kept;
            continue;
        }
        while stack
            .last()
            .is_some_and(|open| lines[*open].indent >= indent)
        {
            stack.pop();
        }
        lines[index].parent = stack.last().copied();
        lines[index].depth = stack.len();
        stack.push(index);
    }

    // Later siblings and children, from the bottom up.
    let mut seen_child: Vec<bool> = vec![false; lines.len()];
    let mut seen_root_child = false;
    for index in (0..lines.len()).rev() {
        if lines[index].blank {
            continue;
        }
        let seen = match lines[index].parent {
            Some(parent) => &mut seen_child[parent],
            None => &mut seen_root_child,
        };
        lines[index].is_last = !*seen;
        *seen = true;
    }
    for (index, line) in lines.iter_mut().enumerate() {
        line.has_children = seen_child[index];
    }

    for index in 0..lines.len() {
        let parent_path = lines[index]
            .parent
            .map_or_else(|| root.to_path_buf(), |parent| lines[parent].path.clone());
        let path = if lines[index].blank {
            parent_path
        } else {
            lines[index]
                .name
                .split('/')
                .filter(|segment| !segment.is_empty())
                .fold(parent_path, |path, segment| path.join(segment))
        };
        lines[index].path = path;
        lines[index].guides = guides_for(&lines, index);
    }
    lines
}

/// Guides in a line's indentation: its own hook under its parent, then a
/// through-line for each ancestor that still has entries below.
fn guides_for(lines: &[ShapeLine], index: usize) -> Vec<(usize, char)> {
    let line = &lines[index];
    let mut guides = Vec::new();
    let Some(parent) = line.parent else {
        return guides;
    };
    let own = if line.blank {
        // Continue the parent's guide only when more of its entries follow.
        let continues = lines[index + 1..]
            .iter()
            .take_while(|later| later.blank || later.indent > lines[parent].indent)
            .any(|later| !later.blank && later.parent == Some(parent));
        continues.then_some(GUIDE_THROUGH)
    } else if line.is_last {
        Some(GUIDE_LAST)
    } else {
        Some(GUIDE_THROUGH)
    };
    if let Some(glyph) = own {
        guides.push((lines[parent].indent, glyph));
    }
    let mut ancestor = parent;
    while let Some(above) = lines[ancestor].parent {
        if !lines[ancestor].is_last {
            guides.push((lines[above].indent, GUIDE_THROUGH));
        }
        ancestor = above;
    }
    guides.retain(|(column, _)| *column < line.indent);
    guides.sort_unstable_by_key(|(column, _)| *column);
    guides
}

/// The text of one entry at `depth`.
pub(crate) fn entry_line(depth: usize, name: &str, is_dir: bool) -> String {
    let mut line = INDENT.repeat(depth);
    line.push_str(name);
    if is_dir {
        line.push('/');
    }
    line
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shape(text: &str) -> Vec<ShapeLine> {
        parse_shape(text, Path::new("/p"))
    }

    #[test]
    fn indentation_nests_entries_and_marks_last_children() {
        let lines = shape("src/\n  app/\n    mod.rs\n  main.rs\nREADME.md");
        assert_eq!(lines[1].parent, Some(0));
        assert_eq!(lines[2].parent, Some(1));
        assert_eq!(lines[3].parent, Some(0));
        assert!(lines[0].has_children && lines[1].has_children);
        assert!(!lines[1].is_last && lines[3].is_last);
        assert_eq!(lines[2].path, Path::new("/p/src/app/mod.rs"));
        assert_eq!(lines[3].guides, vec![(0, GUIDE_LAST)]);
        // `mod.rs` hooks under `app` and continues `src`'s guide past `app`.
        assert_eq!(lines[2].guides, vec![(0, GUIDE_THROUGH), (2, GUIDE_LAST)]);
    }

    #[test]
    fn the_shape_follows_edits() {
        // Deleting `main.rs` makes `app` the last child of `src`.
        let lines = shape("src/\n  app/\n    mod.rs\nREADME.md");
        assert!(lines[1].is_last);
        assert_eq!(lines[2].guides, vec![(2, GUIDE_LAST)]);
        // Outdenting `mod.rs` moves it out of `app`.
        let lines = shape("src/\n  app/\n  mod.rs\n");
        assert_eq!(lines[2].parent, Some(0));
        assert!(!lines[1].has_children);
    }

    #[test]
    fn blank_lines_keep_guides_running_between_entries() {
        let lines = shape("src/\n  a.rs\n  \n  b.rs");
        assert!(lines[2].blank);
        assert_eq!(lines[2].parent, Some(0));
        assert_eq!(lines[2].guides, vec![(0, GUIDE_THROUGH)]);
        assert!(!lines[1].is_last);
    }
}
