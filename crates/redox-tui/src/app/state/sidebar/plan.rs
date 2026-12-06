//! Turns the edited sidebar text into filesystem changes and applies them.
//!
//! Entries are matched by name within each listed directory, as in the explorer
//! popup: a missing and an added name between the same neighbours are a rename.
//! A name that disappears from one directory and appears in another, uniquely,
//! is a move. Everything else is a creation or a confirmed deletion, except
//! that a new line put from yanked tree lines copies the entry it was yanked
//! from.

use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};

use super::super::explorer::{
    AppliedExplorerChanges, AppliedExplorerEntryChange, AppliedExplorerRename,
    DELETE_TARGET_DISPLAY_LIMIT, DELETE_TARGET_SCAN_LIMIT, ExplorerUndoStep, create_dirs,
    is_real_directory, move_entry, normalize_explorer_entry_name, roll_back_explorer_steps,
    same_filesystem_entry,
};
use super::super::{StatusMessageStyle, status_key};
use super::SidebarEntry;
use super::tree::ShapeLine;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TreeOp {
    /// A rename, a move to another directory, or both.
    Move {
        from: PathBuf,
        to: PathBuf,
        is_dir: bool,
    },
    Delete {
        path: PathBuf,
        is_dir: bool,
    },
    Create {
        path: PathBuf,
        is_dir: bool,
    },
    /// A copy of an entry, contents and all.
    Copy {
        from: PathBuf,
        to: PathBuf,
        is_dir: bool,
    },
}

#[derive(Debug, Clone, Default)]
pub(crate) struct TreePlan {
    pub(crate) ops: Vec<TreeOp>,
    /// The existing entry each line stands for, when it matches one.
    pub(crate) origins: Vec<Option<PathBuf>>,
}

impl TreePlan {
    pub(crate) fn deletions(&self) -> impl Iterator<Item = (&Path, bool)> {
        self.ops.iter().filter_map(|op| match op {
            TreeOp::Delete { path, is_dir } => Some((path.as_path(), *is_dir)),
            _ => None,
        })
    }

    fn move_sources(&self) -> Vec<&Path> {
        self.ops
            .iter()
            .filter_map(|op| match op {
                TreeOp::Move { from, .. } => Some(from.as_path()),
                _ => None,
            })
            .collect()
    }
}

/// What is known about the directories on disk.
pub(crate) struct Snapshot<'a> {
    pub(crate) root: &'a Path,
    /// Listings as they were put into the text.
    pub(crate) listings: &'a HashMap<PathBuf, Vec<SidebarEntry>>,
    /// Directories whose listing is in the text; others only gain entries.
    pub(crate) expanded: &'a HashSet<PathBuf>,
}

struct Work {
    /// The existing directory these lines describe, if any.
    original: Option<PathBuf>,
    /// Where the directory lives once written.
    target: PathBuf,
    lines: Vec<usize>,
}

/// An existing entry that no line names where it was.
struct Missing {
    /// The directory it was missed from; renames pair within one.
    dir: usize,
    /// The nearest unchanged entry above it.
    anchor: Option<String>,
    path: PathBuf,
    name: String,
    is_dir: bool,
    /// Its listing was read for entries moved out before it is deleted.
    opened: bool,
}

/// A line that names no existing entry where it sits.
struct Added {
    /// The listed directory it was added to, if it sits in one.
    dir: Option<usize>,
    anchor: Option<String>,
    index: usize,
}

/// Entries still to be matched while the plan is built.
struct Planner<'a> {
    lines: &'a [ShapeLine],
    children: Vec<Vec<usize>>,
    snapshot: &'a Snapshot<'a>,
    plan: TreePlan,
    targets: Vec<PathBuf>,
    missing: Vec<Missing>,
    added: Vec<Added>,
    /// Lines that are new entries for certain.
    creations: Vec<usize>,
    work: VecDeque<Work>,
    next_dir: usize,
}

pub(crate) fn plan_tree(lines: &[ShapeLine], snapshot: &Snapshot<'_>) -> anyhow::Result<TreePlan> {
    let mut children: Vec<Vec<usize>> = vec![Vec::new(); lines.len()];
    let mut top = Vec::new();
    for (index, line) in lines.iter().enumerate().filter(|(_, line)| !line.blank) {
        match line.parent {
            Some(parent) if !lines[parent].is_dir => anyhow::bail!(
                "line {}: '{}' is inside the file '{}'",
                index + 1,
                line.name,
                lines[parent].name
            ),
            Some(parent) => children[parent].push(index),
            None => top.push(index),
        }
    }

    let mut planner = Planner {
        lines,
        children,
        snapshot,
        plan: TreePlan {
            ops: Vec::new(),
            origins: vec![None; lines.len()],
        },
        targets: vec![PathBuf::new(); lines.len()],
        missing: Vec::new(),
        added: Vec::new(),
        creations: Vec::new(),
        work: VecDeque::from([Work {
            original: Some(snapshot.root.to_path_buf()),
            target: snapshot.root.to_path_buf(),
            lines: top,
        }]),
        next_dir: 0,
    };

    // Each step runs once the ones before it find nothing more, so a name that
    // moved is never taken for a rename, and moves out of renamed, new, or
    // deleted directories are seen before anything is deleted.
    loop {
        while let Some(item) = planner.work.pop_front() {
            planner.plan_directory(item)?;
        }
        if planner.pair_moves()
            || planner.pair_renames(true)
            || planner.open_new_directories()
            || planner.open_deleted_directories()
            || planner.pair_renames(false)
        {
            continue;
        }
        break;
    }

    let Planner {
        mut plan,
        targets,
        missing,
        added,
        mut creations,
        ..
    } = planner;
    let deleted: Vec<(PathBuf, bool)> = missing
        .into_iter()
        .map(|missing| (missing.path, missing.is_dir))
        .collect();
    // Entries inside a deleted directory go with it.
    let deletions: Vec<(PathBuf, bool)> = deleted
        .iter()
        .filter(|(path, _)| {
            !deleted
                .iter()
                .any(|(other, is_dir)| *is_dir && other != path && path.starts_with(other))
        })
        .cloned()
        .collect();
    creations.extend(added.into_iter().map(|added| added.index));
    plan.ops.extend(
        deletions
            .into_iter()
            .map(|(path, is_dir)| TreeOp::Delete { path, is_dir }),
    );
    plan.ops
        .extend(creations.into_iter().map(|index| TreeOp::Create {
            path: targets[index].clone(),
            is_dir: lines[index].is_dir,
        }));
    validate(&plan, snapshot.root)?;
    Ok(plan)
}

impl Planner<'_> {
    fn plan_directory(&mut self, item: Work) -> anyhow::Result<()> {
        let lines = self.lines;
        let mut names: HashMap<String, usize> = HashMap::new();
        let mut desired: Vec<(String, usize)> = Vec::new();
        for &index in &item.lines {
            let name = normalize_explorer_entry_name(&lines[index].name, index + 1)?;
            if names.insert(name.clone(), index).is_some() {
                anyhow::bail!("line {}: duplicate entry '{name}'", index + 1);
            }
            self.targets[index] = name
                .split('/')
                .fold(item.target.clone(), |path, segment| path.join(segment));
            desired.push((name, index));
        }

        let snapshot = self.snapshot;
        let listing = item.original.as_ref().and_then(|original| {
            (original.as_path() == snapshot.root || snapshot.expanded.contains(original))
                .then(|| snapshot.listings.get(original))
                .flatten()
        });
        let (Some(original), Some(listing)) = (item.original.as_ref(), listing) else {
            // A new or unlisted directory: every line adds an entry.
            self.added.extend(item.lines.iter().map(|&index| Added {
                dir: None,
                anchor: None,
                index,
            }));
            return Ok(());
        };
        let dir = self.next_dir;
        self.next_dir += 1;
        let existing: HashSet<&str> = listing.iter().map(|entry| entry.name.as_str()).collect();

        let mut anchor: Option<String> = None;
        for entry in listing {
            match names.get(&entry.name) {
                Some(&index) => {
                    if entry.is_dir != lines[index].is_dir {
                        anyhow::bail!(
                            "line {}: '{}' cannot change between file and directory",
                            index + 1,
                            entry.name
                        );
                    }
                    self.follow(original.join(&entry.name), index);
                    anchor = Some(entry.name.clone());
                }
                None => self.missing.push(Missing {
                    dir,
                    anchor: anchor.clone(),
                    path: original.join(&entry.name),
                    name: entry.name.clone(),
                    is_dir: entry.is_dir,
                    opened: false,
                }),
            }
        }
        let mut anchor: Option<String> = None;
        for (name, index) in desired {
            if existing.contains(name.as_str()) {
                anchor = Some(name);
            } else {
                self.added.push(Added {
                    dir: Some(dir),
                    anchor: anchor.clone(),
                    index,
                });
            }
        }
        Ok(())
    }

    /// Line `index` stands for the existing entry `from`; a directory's lines
    /// are then matched against its listing.
    fn follow(&mut self, from: PathBuf, index: usize) {
        if self.lines[index].is_dir {
            self.work.push_back(Work {
                original: Some(from.clone()),
                target: self.targets[index].clone(),
                lines: self.children[index].clone(),
            });
        }
        self.plan.origins[index] = Some(from);
    }

    fn take_pair(&mut self, missing: usize, added: usize) {
        let missing = self.missing.remove(missing);
        let added = self.added.remove(added);
        self.plan.ops.push(TreeOp::Move {
            from: missing.path.clone(),
            to: self.targets[added.index].clone(),
            is_dir: missing.is_dir,
        });
        self.follow(missing.path, added.index);
    }

    fn added_name(&self, added: &Added) -> String {
        self.targets[added.index]
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default()
    }

    /// A name and kind that went missing once and appeared once is a move.
    fn pair_moves(&mut self) -> bool {
        let mut missing_count: HashMap<(String, bool), usize> = HashMap::new();
        for missing in &self.missing {
            *missing_count
                .entry((missing.name.clone(), missing.is_dir))
                .or_default() += 1;
        }
        let mut added_count: HashMap<(String, bool), usize> = HashMap::new();
        for added in &self.added {
            let key = (self.added_name(added), self.lines[added.index].is_dir);
            *added_count.entry(key).or_default() += 1;
        }
        let mut paired = false;
        loop {
            let pair = self.added.iter().enumerate().find_map(|(added_at, added)| {
                let key = (self.added_name(added), self.lines[added.index].is_dir);
                if added_count.get(&key) != Some(&1) || missing_count.get(&key) != Some(&1) {
                    return None;
                }
                let missing_at = self
                    .missing
                    .iter()
                    .position(|missing| missing.name == key.0 && missing.is_dir == key.1)?;
                Some((missing_at, added_at))
            });
            let Some((missing_at, added_at)) = pair else {
                return paired;
            };
            self.take_pair(missing_at, added_at);
            paired = true;
        }
    }

    /// Within one directory, a missing and an added entry of the same kind
    /// below the same unchanged neighbour are a rename, as in the popup.
    fn pair_renames(&mut self, directories: bool) -> bool {
        let mut paired = false;
        loop {
            let pair = self
                .missing
                .iter()
                .enumerate()
                .filter(|(_, missing)| missing.is_dir == directories && !missing.opened)
                .find_map(|(missing_at, missing)| {
                    let added_at = self.added.iter().position(|added| {
                        added.dir == Some(missing.dir)
                            && added.anchor == missing.anchor
                            && self.lines[added.index].is_dir == directories
                    })?;
                    Some((missing_at, added_at))
                });
            let Some((missing_at, added_at)) = pair else {
                return paired;
            };
            self.take_pair(missing_at, added_at);
            paired = true;
        }
    }

    /// Directories that match nothing are new; entries moved into them can
    /// now be matched.
    fn open_new_directories(&mut self) -> bool {
        let lines = self.lines;
        let (new, rest): (Vec<Added>, Vec<Added>) = std::mem::take(&mut self.added)
            .into_iter()
            .partition(|added| lines[added.index].is_dir);
        self.added = rest;
        for added in &new {
            self.creations.push(added.index);
            self.work.push_back(Work {
                original: None,
                target: self.targets[added.index].clone(),
                lines: self.children[added.index].clone(),
            });
        }
        !new.is_empty()
    }

    /// A deleted directory's listed entries may have moved out of it first.
    fn open_deleted_directories(&mut self) -> bool {
        let snapshot = self.snapshot;
        let mut opened = false;
        let mut found = Vec::new();
        for missing in self.missing.iter_mut().filter(|missing| {
            missing.is_dir && !missing.opened && snapshot.expanded.contains(&missing.path)
        }) {
            missing.opened = true;
            let Some(listing) = snapshot.listings.get(&missing.path) else {
                continue;
            };
            found.extend(listing.iter().map(|entry| Missing {
                dir: usize::MAX,
                anchor: None,
                path: missing.path.join(&entry.name),
                name: entry.name.clone(),
                is_dir: entry.is_dir,
                opened: false,
            }));
            opened = true;
        }
        for mut entry in found {
            // Nothing is added to a deleted directory, so these only move.
            entry.dir = self.next_dir;
            self.next_dir += 1;
            self.missing.push(entry);
        }
        opened
    }
}

/// Turns the creation of each put copy into a copy of its source. `copies`
/// pairs a yanked entry with where a put line of it was, newest last.
pub(crate) fn apply_copies(plan: &mut TreePlan, copies: &[(PathBuf, PathBuf)]) {
    if copies.is_empty() {
        return;
    }
    for op in &mut plan.ops {
        let TreeOp::Create { path, is_dir } = op else {
            continue;
        };
        let source = copies.iter().rev().find(|(from, to)| {
            to == path && fs::symlink_metadata(from).is_ok_and(|meta| meta.is_dir() == *is_dir)
        });
        if let Some((from, _)) = source {
            *op = TreeOp::Copy {
                from: from.clone(),
                to: path.clone(),
                is_dir: *is_dir,
            };
        }
    }
    // A copied directory brings its contents, so their lines need nothing more.
    let copied: Vec<(PathBuf, PathBuf)> = plan
        .ops
        .iter()
        .filter_map(|op| match op {
            TreeOp::Copy {
                from,
                to,
                is_dir: true,
            } => Some((from.clone(), to.clone())),
            _ => None,
        })
        .collect();
    plan.ops.retain(|op| {
        let (TreeOp::Create { path, .. } | TreeOp::Copy { to: path, .. }) = op else {
            return true;
        };
        !copied.iter().any(|(from, to)| {
            path != to
                && path
                    .strip_prefix(to)
                    .is_ok_and(|inner| fs::symlink_metadata(from.join(inner)).is_ok())
        })
    });
}

fn validate(plan: &TreePlan, root: &Path) -> anyhow::Result<()> {
    let label = |path: &Path| relative_label(root, path);
    let vacated: Vec<&Path> = plan
        .ops
        .iter()
        .filter_map(|op| match op {
            TreeOp::Move { from, .. } => Some(from.as_path()),
            TreeOp::Delete { path, .. } => Some(path.as_path()),
            TreeOp::Create { .. } | TreeOp::Copy { .. } => None,
        })
        .collect();
    let mut claimed = HashSet::new();
    for op in &plan.ops {
        let (target, source) = match op {
            TreeOp::Move { from, to, .. } => (to, Some(from)),
            TreeOp::Create { path, .. } => (path, None),
            TreeOp::Copy { from, to, .. } => {
                if fs::symlink_metadata(from).is_err() {
                    anyhow::bail!("'{}' no longer exists", label(from));
                }
                (to, None)
            }
            TreeOp::Delete { .. } => continue,
        };
        if !claimed.insert(target.clone()) {
            anyhow::bail!("'{}' appears twice", label(target));
        }
        if let Some(source) = source {
            if !source.exists() && fs::symlink_metadata(source).is_err() {
                anyhow::bail!("'{}' no longer exists", label(source));
            }
            if target != source && target.starts_with(source) {
                anyhow::bail!("cannot move '{}' inside itself", label(source));
            }
        }
        let occupied = fs::symlink_metadata(target).is_ok();
        let freed = vacated.iter().any(|vacated| target.starts_with(vacated));
        let same_entry = source.is_some_and(|source| same_filesystem_entry(target, source));
        if occupied && !freed && !same_entry {
            anyhow::bail!("'{}' already exists", label(target));
        }
    }
    Ok(())
}

pub(crate) fn relative_label(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

/// The confirmation shown before deleting: every entry that will be removed,
/// including directory contents, but not entries moved out of them first.
pub(crate) fn delete_confirmation_lines(
    plan: &TreePlan,
    root: &Path,
) -> Vec<(String, StatusMessageStyle)> {
    let moved = plan.move_sources();
    let mut targets = Vec::new();
    for (path, is_dir) in plan.deletions() {
        let descend = is_dir && is_real_directory(path);
        targets.push(label_entry(root, path, descend));
        if descend {
            collect_contents(root, path, &moved, &mut targets);
        }
    }
    targets.sort_by_key(|target| target.to_lowercase());
    let total = targets.len();
    let more = if total >= DELETE_TARGET_SCAN_LIMIT {
        "+"
    } else {
        ""
    };
    let noun = if total == 1 { "entry" } else { "entries" };
    let mut lines = vec![(
        format!("confirm deletion of {total}{more} {noun}:"),
        StatusMessageStyle::Normal,
    )];
    lines.extend(
        targets
            .into_iter()
            .take(DELETE_TARGET_DISPLAY_LIMIT)
            .map(|target| (format!(" {target}"), StatusMessageStyle::Normal)),
    );
    if total > DELETE_TARGET_DISPLAY_LIMIT {
        lines.push((
            format!(" …and {}{more} more", total - DELETE_TARGET_DISPLAY_LIMIT),
            StatusMessageStyle::Dim,
        ));
    }
    // Moves happen in the same write, so they are shown before it is confirmed.
    let mut moves: Vec<String> = plan
        .ops
        .iter()
        .filter_map(|op| match op {
            TreeOp::Move { from, to, is_dir } if from != to => Some(format!(
                "{} -> {}",
                label_entry(root, from, *is_dir),
                label_entry(root, to, *is_dir)
            )),
            _ => None,
        })
        .collect();
    if !moves.is_empty() {
        moves.sort_by_key(|line| line.to_lowercase());
        let count = moves.len();
        let noun = if count == 1 { "move" } else { "moves" };
        lines.push((format!("and {count} {noun}:"), StatusMessageStyle::Normal));
        lines.extend(
            moves
                .into_iter()
                .take(DELETE_TARGET_DISPLAY_LIMIT)
                .map(|line| (format!(" {line}"), StatusMessageStyle::Normal)),
        );
        if count > DELETE_TARGET_DISPLAY_LIMIT {
            lines.push((
                format!(" …and {} more", count - DELETE_TARGET_DISPLAY_LIMIT),
                StatusMessageStyle::Dim,
            ));
        }
    }
    lines.push((
        format!("press {}", status_key("y")),
        StatusMessageStyle::Dim,
    ));
    lines
}

fn label_entry(root: &Path, path: &Path, is_dir: bool) -> String {
    let mut label = relative_label(root, path);
    if is_dir {
        label.push('/');
    }
    label
}

fn collect_contents(root: &Path, dir: &Path, moved: &[&Path], targets: &mut Vec<String>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.filter_map(Result::ok) {
        if targets.len() >= DELETE_TARGET_SCAN_LIMIT {
            return;
        }
        let path = entry.path();
        if moved.contains(&path.as_path()) {
            continue;
        }
        // Deletion removes symlinks themselves, so never descend into their targets.
        let is_dir = entry.file_type().is_ok_and(|kind| kind.is_dir());
        targets.push(label_entry(root, &path, is_dir));
        if is_dir {
            collect_contents(root, &path, moved, targets);
        }
    }
}

/// A deletion that failed after everything else was committed.
pub(crate) struct UnfinishedDeletion {
    pub(crate) path: PathBuf,
    pub(crate) restored: bool,
    pub(crate) message: String,
}

/// Applies `plan` as one transaction. Sources and deletions are first moved
/// aside into the root, deepest first, so nested renames and moves never lose
/// track of each other; then entries are placed shallowest first. Removing the
/// deleted entries is the last step.
pub(crate) fn execute_plan(
    plan: &TreePlan,
    root: &Path,
) -> anyhow::Result<Vec<UnfinishedDeletion>> {
    let mut journal = Vec::new();
    let staged = match apply_steps(plan, root, &mut journal) {
        Ok(staged) => staged,
        Err(error) => {
            let stranded = roll_back_explorer_steps(journal);
            if stranded.is_empty() {
                anyhow::bail!("{error:#}; no changes were made");
            }
            anyhow::bail!(
                "{error:#}; rollback incomplete, check {}",
                stranded.join(", ")
            );
        }
    };

    let mut unfinished = Vec::new();
    for (path, temporary, is_dir) in staged {
        let removed = if is_dir {
            fs::remove_dir_all(&temporary)
        } else {
            fs::remove_file(&temporary)
        };
        let Err(error) = removed else {
            continue;
        };
        let restored = fs::rename(&temporary, &path).is_ok();
        let location = if restored { &path } else { &temporary };
        unfinished.push(UnfinishedDeletion {
            message: format!("could not finish deleting {}: {error}", location.display()),
            path,
            restored,
        });
    }
    Ok(unfinished)
}

fn depth(path: &Path) -> usize {
    path.components().count()
}

fn apply_steps(
    plan: &TreePlan,
    root: &Path,
    journal: &mut Vec<ExplorerUndoStep>,
) -> anyhow::Result<Vec<(PathBuf, PathBuf, bool)>> {
    // Copies are taken first, while every source is where it was, and are
    // then placed like moved entries.
    let mut placements: Vec<(PathBuf, Option<PathBuf>, bool)> = Vec::new();
    for (index, op) in plan.ops.iter().enumerate() {
        let TreeOp::Copy { from, to, is_dir } = op else {
            continue;
        };
        let temporary = temporary_path(root, &format!("copy_{index}"))?;
        journal.push(ExplorerUndoStep::Copied(temporary.clone()));
        copy_entry(from, &temporary)?;
        placements.push((to.clone(), Some(temporary), *is_dir));
    }
    let mut sources: Vec<(&Path, Option<&Path>, bool)> = plan
        .ops
        .iter()
        .filter_map(|op| match op {
            TreeOp::Move { from, to, is_dir } if from != to => {
                Some((from.as_path(), Some(to.as_path()), *is_dir))
            }
            TreeOp::Delete { path, is_dir } => Some((path.as_path(), None, *is_dir)),
            _ => None,
        })
        .collect();
    sources.sort_by_key(|(path, _, _)| std::cmp::Reverse(depth(path)));

    let mut staged_deletions = Vec::new();
    for (index, (source, target, is_dir)) in sources.into_iter().enumerate() {
        let temporary = temporary_path(root, &index.to_string())?;
        move_entry(source, &temporary, journal)?;
        match target {
            Some(target) => placements.push((target.to_path_buf(), Some(temporary), is_dir)),
            None => staged_deletions.push((source.to_path_buf(), temporary, is_dir)),
        }
    }
    for op in &plan.ops {
        if let TreeOp::Create { path, is_dir } = op {
            placements.push((path.clone(), None, *is_dir));
        }
    }
    placements.sort_by_key(|(target, _, _)| depth(target));

    for (target, temporary, is_dir) in placements {
        if let Some(parent) = target.parent() {
            create_dirs(parent, journal)?;
        }
        match temporary {
            Some(temporary) => {
                if fs::symlink_metadata(&target).is_ok() {
                    anyhow::bail!("'{}' already exists", relative_label(root, &target));
                }
                move_entry(&temporary, &target, journal)?;
            }
            None if is_dir => create_dirs(&target, journal)?,
            None => {
                // Never truncate: the path may have appeared since planning.
                fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&target)
                    .map_err(|error| match error.kind() {
                        std::io::ErrorKind::AlreadyExists => {
                            anyhow::anyhow!("'{}' already exists", relative_label(root, &target))
                        }
                        _ => error.into(),
                    })?;
                journal.push(ExplorerUndoStep::CreatedFile(target));
            }
        }
    }
    Ok(staged_deletions)
}

fn temporary_path(root: &Path, tag: &str) -> anyhow::Result<PathBuf> {
    (0..10_000)
        .map(|attempt| root.join(format!(".redox_tree_tmp_{tag}_{attempt}")))
        .find(|candidate| fs::symlink_metadata(candidate).is_err())
        .ok_or_else(|| anyhow::anyhow!("failed to allocate a temporary path"))
}

/// Copies `from` to `to`, a directory with everything in it. Symlinks are
/// copied as links, never followed.
fn copy_entry(from: &Path, to: &Path) -> anyhow::Result<()> {
    let kind = fs::symlink_metadata(from)?.file_type();
    if kind.is_dir() {
        fs::create_dir(to)?;
        for entry in fs::read_dir(from)? {
            let entry = entry?;
            copy_entry(&entry.path(), &to.join(entry.file_name()))?;
        }
    } else if kind.is_symlink() {
        #[cfg(unix)]
        std::os::unix::fs::symlink(fs::read_link(from)?, to)?;
        #[cfg(not(unix))]
        fs::copy(from, to)?;
    } else {
        fs::copy(from, to)?;
    }
    Ok(())
}

/// The same changes in the shape the explorer's summary and session sync use.
pub(crate) fn applied_changes(
    plan: &TreePlan,
    root: &Path,
    unfinished: &[UnfinishedDeletion],
) -> AppliedExplorerChanges {
    let mut changes = AppliedExplorerChanges::default();
    for op in &plan.ops {
        match op {
            TreeOp::Move { from, to, is_dir } if from != to => {
                changes.renamed_entries.push(AppliedExplorerRename {
                    old_name: relative_label(root, from),
                    new_name: relative_label(root, to),
                    old_path: from.clone(),
                    new_path: to.clone(),
                    is_dir: *is_dir,
                })
            }
            TreeOp::Move { .. } => {}
            TreeOp::Delete { path, is_dir } => {
                if unfinished
                    .iter()
                    .any(|unfinished| unfinished.restored && unfinished.path == *path)
                {
                    continue;
                }
                changes.deleted_entries.push(AppliedExplorerEntryChange {
                    name: relative_label(root, path),
                    path: path.clone(),
                    is_dir: *is_dir,
                });
            }
            TreeOp::Create { path, is_dir } => {
                changes.created_entries.push(AppliedExplorerEntryChange {
                    name: relative_label(root, path),
                    path: path.clone(),
                    is_dir: *is_dir,
                })
            }
            TreeOp::Copy { from, to, is_dir } => {
                changes.copied_entries.push(AppliedExplorerRename {
                    old_name: relative_label(root, from),
                    new_name: relative_label(root, to),
                    old_path: from.clone(),
                    new_path: to.clone(),
                    is_dir: *is_dir,
                })
            }
        }
    }
    changes
}

#[cfg(test)]
mod tests {
    use super::super::read_directory;
    use super::super::tree::parse_shape;
    use super::*;

    /// Plans `text` against `root`, with `expanded` directories listed.
    fn plan(root: &Path, expanded: &[&str], text: &str) -> Vec<TreeOp> {
        let expanded: HashSet<PathBuf> = expanded.iter().map(|dir| root.join(dir)).collect();
        let mut listings = HashMap::new();
        for dir in expanded.iter().chain(std::iter::once(&root.to_path_buf())) {
            listings.insert(dir.clone(), read_directory(dir, true));
        }
        let shape = parse_shape(text, root);
        plan_tree(
            &shape,
            &Snapshot {
                root,
                listings: &listings,
                expanded: &expanded,
            },
        )
        .unwrap()
        .ops
    }

    fn project() -> (tempfile::TempDir, PathBuf) {
        let directory = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(directory.path()).unwrap();
        fs::create_dir_all(root.join("docs")).unwrap();
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(root.join("docs/guide.md"), "").unwrap();
        fs::write(root.join("src/main.rs"), "").unwrap();
        fs::write(root.join("README.md"), "").unwrap();
        fs::write(root.join("a.txt"), "").unwrap();
        (directory, root)
    }

    fn moved(root: &Path, from: &str, to: &str, is_dir: bool) -> TreeOp {
        TreeOp::Move {
            from: root.join(from),
            to: root.join(to),
            is_dir,
        }
    }

    #[test]
    fn unchanged_text_plans_nothing() {
        let (_directory, root) = project();
        let text = "docs/\n  guide.md\nsrc/\nREADME.md\na.txt";
        assert_eq!(plan(&root, &["docs"], text), Vec::new());
    }

    #[test]
    fn a_moved_name_is_not_taken_for_a_rename_beside_it() {
        let (_directory, root) = project();
        // README.md moves into the new `notes/`; a.txt becomes b.txt.
        let text = "docs/\n  guide.md\nsrc/\nnotes/\n  README.md\nb.txt";
        let ops = plan(&root, &["docs"], text);
        assert!(
            ops.contains(&moved(&root, "README.md", "notes/README.md", false)),
            "{ops:?}"
        );
        assert!(
            ops.contains(&moved(&root, "a.txt", "b.txt", false)),
            "{ops:?}"
        );
        assert!(ops.contains(&TreeOp::Create {
            path: root.join("notes"),
            is_dir: true
        }));
        assert!(
            !ops.iter().any(|op| matches!(op, TreeOp::Delete { .. })),
            "{ops:?}"
        );
    }

    #[test]
    fn files_moved_out_of_a_deleted_directory_survive() {
        let (_directory, root) = project();
        let text = "guide.md\nsrc/\nREADME.md\na.txt";
        let ops = plan(&root, &["docs"], text);
        assert!(
            ops.contains(&moved(&root, "docs/guide.md", "guide.md", false)),
            "{ops:?}"
        );
        assert!(ops.contains(&TreeOp::Delete {
            path: root.join("docs"),
            is_dir: true
        }));
        assert_eq!(ops.len(), 2, "{ops:?}");
    }

    #[test]
    fn the_delete_confirmation_lists_moves_too() {
        let (_directory, root) = project();
        let ops = plan(&root, &["docs"], "guide.md\nsrc/\nREADME.md\na.txt");
        let lines: Vec<String> = delete_confirmation_lines(
            &TreePlan {
                ops,
                origins: Vec::new(),
            },
            &root,
        )
        .into_iter()
        .map(|(line, _)| line)
        .collect();
        assert_eq!(
            lines,
            [
                "confirm deletion of 1 entry:",
                " docs/",
                "and 1 move:",
                " docs/guide.md -> guide.md",
                &format!("press {}", status_key("y"))
            ]
        );
    }

    #[test]
    fn renaming_a_directory_keeps_its_contents() {
        let (_directory, root) = project();
        let text = "manual/\n  guide.md\nsrc/\nREADME.md\na.txt";
        let ops = plan(&root, &["docs"], text);
        assert_eq!(ops, vec![moved(&root, "docs", "manual", true)]);
    }
}
