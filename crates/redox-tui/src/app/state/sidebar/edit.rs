//! Keeps line edits in the tree whole. A directory's line takes the lines of
//! its contents with it when it is deleted or moved, and lines that land
//! somewhere new are reindented to sit at that place in the tree, so writing
//! the text moves the entries they name.

/// The tree's lines and selection as they were before one key.
#[derive(Debug, Clone)]
pub(crate) struct Before {
    pub(crate) lines: Vec<String>,
    pub(crate) cursor_line: usize,
    /// The visual selection's anchor and cursor lines, in visual mode.
    pub(crate) visual: Option<(usize, usize)>,
    /// The key began in insert mode, where lines are typed, not moved.
    pub(crate) inserting: bool,
}

/// One key's line edit, made whole.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Fixed {
    pub(crate) lines: Vec<String>,
    pub(crate) change: Change,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Change {
    /// Lines `start..end` of the old text are gone, contents included.
    Deleted { start: usize, end: usize },
    /// Lines `start..end` of the new text were pasted, shifted by `shift`
    /// columns to fit where they landed.
    Pasted {
        start: usize,
        end: usize,
        shift: isize,
    },
    /// Lines `start..end` were indented by `shift` columns.
    Indented {
        start: usize,
        end: usize,
        shift: isize,
    },
    /// The old lines from `from` moved to `start..end`, `shift` columns over.
    Moved {
        from: usize,
        start: usize,
        end: usize,
        shift: isize,
    },
}

impl Change {
    /// Where old line `line` of a moved block is now.
    pub(crate) fn moved_line(&self, line: usize) -> Option<usize> {
        match *self {
            Change::Moved {
                from, start, end, ..
            } => {
                let moved = start + line.checked_sub(from)?;
                (moved < end).then_some(moved)
            }
            _ => None,
        }
    }
}

/// Where a block placed among other lines should sit.
#[derive(Debug, Clone, Copy)]
enum Place {
    /// As deep as the line above allows: inside it when it is an open
    /// directory, as `p` and `o` do.
    Below,
    /// Beside the line below, as `P` and `O` do.
    Above,
    /// As close to this indentation as fits.
    Near(usize),
}

pub(crate) fn indent(line: &str) -> usize {
    line.chars()
        .take_while(|character| *character == ' ' || *character == '\t')
        .count()
}

fn blank(line: &str) -> bool {
    line.trim().is_empty()
}

fn is_dir(line: &str) -> bool {
    line.trim_end().ends_with('/')
}

/// The least indentation among `lines`, ignoring blank ones.
fn base_indent(lines: &[String]) -> usize {
    lines
        .iter()
        .filter(|line| !blank(line))
        .map(|line| indent(line))
        .min()
        .unwrap_or(0)
}

/// Extends the block `start..end` over the contents of the directories in it:
/// the lines after it indented deeper than all of it.
pub(crate) fn subtree_end(lines: &[String], start: usize, end: usize) -> usize {
    let base = base_indent(&lines[start..end]);
    let mut end = end;
    while let Some(next) = (end..lines.len()).find(|row| !blank(&lines[*row])) {
        if indent(&lines[next]) <= base {
            break;
        }
        end = next + 1;
    }
    end
}

/// The indentation a block inserted before row `at` of `lines` takes.
fn fit(lines: &[String], at: usize, place: Place) -> usize {
    let above = lines[..at].iter().rev().find(|line| !blank(line));
    let below = lines[at..].iter().find(|line| !blank(line));
    let deepest = above.map_or(0, |above| {
        let opens = is_dir(above) && below.is_some_and(|below| indent(below) > indent(above));
        indent(above) + if opens { super::tree::INDENT.len() } else { 0 }
    });
    let shallowest = below.map_or(0, |below| indent(below)).min(deepest);
    match place {
        Place::Below => deepest,
        Place::Above => shallowest,
        Place::Near(indent) => indent.clamp(shallowest, deepest),
    }
}

/// `block` with its least indentation moved to `to`, nesting kept.
fn reindent(block: &[String], to: usize) -> (Vec<String>, isize) {
    let from = base_indent(block);
    let lines = block
        .iter()
        .map(|line| {
            if blank(line) {
                return String::new();
            }
            let depth = indent(line) - from + to;
            let name: String = line.chars().skip(indent(line)).collect();
            format!("{}{name}", " ".repeat(depth))
        })
        .collect();
    (lines, to as isize - from as isize)
}

/// The rows where `before` and `after` differ: the common prefix length, and
/// the ends of the differing rows in each.
fn differing(before: &[String], after: &[String]) -> (usize, usize, usize) {
    let prefix = before
        .iter()
        .zip(after)
        .take_while(|(old, new)| old == new)
        .count();
    let suffix = before[prefix..]
        .iter()
        .rev()
        .zip(after[prefix..].iter().rev())
        .take_while(|(old, new)| old == new)
        .count();
    (prefix, before.len() - suffix, after.len() - suffix)
}

/// Makes one key's edit of whole lines fit the tree, or returns `None` when
/// it needs nothing. `after_visual` is the selection's anchor and cursor lines
/// after the key, while still in visual mode.
pub(crate) fn fix_lines(
    before: &Before,
    after: &[String],
    after_visual: Option<(usize, usize)>,
) -> Option<Fixed> {
    if let Some(fixed) = fix_move(before, after, after_visual) {
        return Some(fixed);
    }
    let old = &before.lines;
    let (prefix, old_end, new_end) = differing(old, after);
    if old_end > prefix && new_end == prefix {
        // Lines were deleted: a directory goes with its contents.
        let end = subtree_end(old, prefix, old_end);
        let mut lines = old.clone();
        lines.drain(prefix..end);
        return Some(Fixed {
            lines,
            change: Change::Deleted { start: prefix, end },
        });
    }
    if old_end > prefix
        && old_end == new_end
        && let Some(shift) = common_shift(&old[prefix..old_end], &after[prefix..new_end])
    {
        // `>>` and `<<`: a directory's contents shift with it.
        let end = subtree_end(old, prefix, old_end);
        let mut lines = after.to_vec();
        for row in old_end..end {
            if !blank(&old[row]) {
                let depth = indent(&old[row]).saturating_add_signed(shift);
                let name: String = old[row].chars().skip(indent(&old[row])).collect();
                lines[row] = format!("{}{name}", " ".repeat(depth));
            }
        }
        return Some(Fixed {
            lines,
            change: Change::Indented {
                start: prefix,
                end,
                shift,
            },
        });
    }
    if new_end > prefix && old_end == prefix {
        // Lines were pasted: they take the depth of where they landed. A put
        // below the last line may end the text with a newline it never had.
        let mut new_end = new_end;
        if new_end == after.len() && old.last().is_some_and(|last| !blank(last)) {
            while new_end > prefix + 1 && blank(&after[new_end - 1]) {
                new_end -= 1;
            }
        }
        let block = &after[prefix..new_end];
        let place = if prefix == before.cursor_line + 1 {
            Place::Below
        } else if prefix == before.cursor_line {
            Place::Above
        } else {
            Place::Near(base_indent(block))
        };
        let (block, shift) = reindent(block, fit(old, prefix, place));
        let mut lines = old.clone();
        lines.splice(prefix..prefix, block);
        return Some(Fixed {
            lines,
            change: Change::Pasted {
                start: prefix,
                end: new_end,
                shift,
            },
        });
    }
    None
}

/// The one indentation change between `old` and `new` lines that differ in
/// nothing else.
fn common_shift(old: &[String], new: &[String]) -> Option<isize> {
    let mut shift = None;
    for (old, new) in old.iter().zip(new) {
        if old.trim_start() != new.trim_start() {
            return None;
        }
        if blank(old) {
            continue;
        }
        let this = indent(new) as isize - indent(old) as isize;
        if *shift.get_or_insert(this) != this {
            return None;
        }
    }
    shift.filter(|shift| *shift != 0)
}

/// Where line `line` of `before` is in `after`, one key later, or `None`
/// once it is gone or rewritten among others.
pub(crate) fn follow_line(
    before: &[String],
    after: &[String],
    change: Option<&Change>,
    line: usize,
) -> Option<usize> {
    if let Some(&Change::Moved {
        from, start, end, ..
    }) = change
    {
        let length = end - start;
        if let Some(moved) = change.and_then(|change| change.moved_line(line)) {
            return Some(moved);
        }
        // Lines the block passed shift the other way by its length.
        return Some(
            if start > from && (from + length..start + length).contains(&line) {
                line - length
            } else if start < from && (start..from).contains(&line) {
                line + length
            } else {
                line
            },
        );
    }
    let (prefix, old_end, new_end) = differing(before, after);
    if line < prefix {
        Some(line)
    } else if line >= old_end {
        Some(line + new_end - old_end)
    } else {
        (old_end - prefix == new_end - prefix).then_some(line)
    }
}

/// Visual `J` and `K`: the selected lines and the contents of directories
/// among them move together, past whole lines of what remains.
fn fix_move(
    before: &Before,
    after: &[String],
    after_visual: Option<(usize, usize)>,
) -> Option<Fixed> {
    let ((old_anchor, old_cursor), (new_anchor, new_cursor)) = before.visual.zip(after_visual)?;
    let delta = new_anchor as isize - old_anchor as isize;
    let old = &before.lines;
    if delta == 0 || new_cursor as isize - old_cursor as isize != delta || old.len() != after.len()
    {
        return None;
    }
    let start = old_anchor.min(old_cursor);
    let end = old_anchor.max(old_cursor) + 1;
    let landed = start.checked_add_signed(delta)?;
    if after.get(landed..landed + end - start)? != &old[start..end] {
        return None;
    }
    let end = subtree_end(old, start, end);
    let mut lines = old.clone();
    let block: Vec<String> = lines.drain(start..end).collect();
    let at = start
        .checked_add_signed(delta)
        .unwrap_or(0)
        .min(lines.len());
    let (block, shift) = reindent(&block, fit(&lines, at, Place::Near(base_indent(&block))));
    let moved = block.len();
    lines.splice(at..at, block);
    Some(Fixed {
        lines,
        change: Change::Moved {
            from: start,
            start: at,
            end: at + moved,
            shift,
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(text: &str) -> Vec<String> {
        text.split('\n').map(str::to_string).collect()
    }

    fn before(text: &str, cursor_line: usize, visual: Option<(usize, usize)>) -> Before {
        Before {
            lines: lines(text),
            cursor_line,
            visual,
            inserting: false,
        }
    }

    fn fixed_text(fixed: Option<Fixed>) -> String {
        fixed.expect("a fix").lines.join("\n")
    }

    const TREE: &str = "docs/\n  a.md\n  deep/\n    b.md\nsrc/\nREADME.md";

    #[test]
    fn deleting_a_directory_line_takes_its_contents() {
        let state = before(TREE, 0, None);
        let fixed = fix_lines(
            &state,
            &lines("  a.md\n  deep/\n    b.md\nsrc/\nREADME.md"),
            None,
        );
        assert_eq!(
            fixed.as_ref().map(|fixed| &fixed.change),
            Some(&Change::Deleted { start: 0, end: 4 })
        );
        assert_eq!(fixed_text(fixed), "src/\nREADME.md");
        // A file's line goes alone.
        let state = before(TREE, 1, None);
        let after = lines("docs/\n  deep/\n    b.md\nsrc/\nREADME.md");
        assert_eq!(
            fixed_text(fix_lines(&state, &after, None)),
            after.join("\n")
        );
    }

    #[test]
    fn pasted_lines_take_the_depth_where_they_land() {
        // `p` below an open directory puts the lines inside it.
        let state = before(TREE, 2, None);
        let after = lines("docs/\n  a.md\n  deep/\nx/\n  y.md\n    b.md\nsrc/\nREADME.md");
        assert_eq!(
            fixed_text(fix_lines(&state, &after, None)),
            "docs/\n  a.md\n  deep/\n    x/\n      y.md\n    b.md\nsrc/\nREADME.md"
        );
        // `P` above a line sits beside it.
        let state = before(TREE, 4, None);
        let after = lines("docs/\n  a.md\n  deep/\n    b.md\n    x.md\nsrc/\nREADME.md");
        assert_eq!(
            fixed_text(fix_lines(&state, &after, None)),
            "docs/\n  a.md\n  deep/\n    b.md\nx.md\nsrc/\nREADME.md"
        );
        // Below the last line of a directory, the lines stay in it.
        let state = before(TREE, 3, None);
        let after = lines("docs/\n  a.md\n  deep/\n    b.md\nx.md\nsrc/\nREADME.md");
        assert_eq!(
            fixed_text(fix_lines(&state, &after, None)),
            "docs/\n  a.md\n  deep/\n    b.md\n    x.md\nsrc/\nREADME.md"
        );
    }

    #[test]
    fn moving_lines_carries_directory_contents_into_and_out_of_directories() {
        // `J` on README.md at the end does nothing; `K` takes it past src/.
        let state = before(TREE, 5, Some((5, 5)));
        let after = lines("docs/\n  a.md\n  deep/\n    b.md\nREADME.md\nsrc/");
        let fixed = fix_lines(&state, &after, Some((4, 4))).unwrap();
        assert_eq!(fixed.change.moved_line(5), Some(4));
        // Another `K` puts it inside docs/deep/, past b.md's line.
        let state = before(&fixed.lines.join("\n"), 4, Some((4, 4)));
        let after = lines("docs/\n  a.md\n  deep/\nREADME.md\n    b.md\nsrc/");
        let fixed = fix_lines(&state, &after, Some((3, 3))).unwrap();
        assert_eq!(
            fixed.lines.join("\n"),
            "docs/\n  a.md\n  deep/\n    README.md\n    b.md\nsrc/"
        );
        // `J` on docs/ takes all of it below src/.
        let state = before(TREE, 0, Some((0, 0)));
        let after = lines("  a.md\ndocs/\n  deep/\n    b.md\nsrc/\nREADME.md");
        let fixed = fix_lines(&state, &after, Some((1, 1))).unwrap();
        assert_eq!(
            fixed.lines.join("\n"),
            "src/\ndocs/\n  a.md\n  deep/\n    b.md\nREADME.md"
        );
        assert_eq!(fixed.change.moved_line(0), Some(1));
        // `K` on a first child leaves its directory.
        let state = before(TREE, 1, Some((1, 1)));
        let after = lines("  a.md\ndocs/\n  deep/\n    b.md\nsrc/\nREADME.md");
        assert_eq!(
            fixed_text(fix_lines(&state, &after, Some((0, 0)))),
            "a.md\ndocs/\n  deep/\n    b.md\nsrc/\nREADME.md"
        );
    }

    #[test]
    fn indenting_a_directory_line_shifts_its_contents() {
        let state = before(TREE, 2, None);
        let after = lines(&TREE.replacen("  deep/", "deep/", 1));
        let fixed = fix_lines(&state, &after, None).unwrap();
        assert_eq!(
            fixed.lines.join("\n"),
            "docs/\n  a.md\ndeep/\n  b.md\nsrc/\nREADME.md"
        );
        let state = before("docs/\nsrc/\n  main.rs", 1, None);
        let fixed = fix_lines(&state, &lines("docs/\n  src/\n  main.rs"), None).unwrap();
        assert_eq!(fixed.lines.join("\n"), "docs/\n  src/\n    main.rs");
    }

    #[test]
    fn edits_within_lines_need_nothing() {
        let state = before(TREE, 5, None);
        assert_eq!(
            fix_lines(&state, &lines(&TREE.replace("README", "READ")), None),
            None
        );
    }
}
