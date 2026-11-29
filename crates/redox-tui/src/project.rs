//! Per-project metadata: pinned tabs, the pinboard, and the previous session.
//!
//! Inside a project (a directory with `.redox`, or a git work tree) it lives
//! in `.redox/` at the root, like `.vscode` or `.idea`. Elsewhere it lives in
//! Redox's state directory, keyed by the launch directory, so opening a
//! stray folder never leaves a `.redox` behind.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// The directory at a project's root that holds Redox's metadata for it.
pub(crate) const PROJECT_DIR: &str = ".redox";
const TABS_FILE: &str = "tabs.json";
const PINBOARD_FILE: &str = "pinboard.json";
const SESSION_FILE: &str = "session.json";
/// Written once, when Redox creates `.redox`: its state is per user, so git
/// ignores the whole directory. Delete it to share what is inside.
const GITIGNORE: &str = "# Created by Redox: this directory holds per-user editor state.\n*\n";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Project {
    root: PathBuf,
    /// Where the metadata files go.
    dir: PathBuf,
}

#[derive(Serialize, Deserialize, Default)]
struct TabsFile {
    /// Relative to the project root where possible, in tab order.
    pinned: Vec<PathBuf>,
}

impl Project {
    /// The project `start` belongs to: the nearest directory holding
    /// `.redox`, else the nearest git work tree, else `start` alone.
    pub(crate) fn locate(start: &Path) -> Self {
        let nearest = |marker: &str| {
            start
                .ancestors()
                .find(|dir| dir.join(marker).exists())
                .map(Path::to_path_buf)
        };
        match nearest(PROJECT_DIR).or_else(|| nearest(".git")) {
            Some(root) => Self::in_tree(root),
            None => Self {
                dir: crate::storage::directory_state_dir(start),
                root: start.to_path_buf(),
            },
        }
    }

    /// A project whose metadata lives in `root/.redox`.
    pub(crate) fn in_tree(root: PathBuf) -> Self {
        Self {
            dir: root.join(PROJECT_DIR),
            root,
        }
    }

    pub(crate) fn root(&self) -> &Path {
        &self.root
    }

    pub(crate) fn session_path(&self) -> PathBuf {
        self.dir.join(SESSION_FILE)
    }

    pub(crate) fn pinboard_path(&self) -> PathBuf {
        self.dir.join(PINBOARD_FILE)
    }

    /// Pinned tabs, in order, as absolute paths.
    pub(crate) fn load_pinned_tabs(&self) -> io::Result<Vec<PathBuf>> {
        let tabs: TabsFile = match fs::read(self.dir.join(TABS_FILE)) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(io::Error::other)?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => TabsFile::default(),
            Err(error) => return Err(error),
        };
        Ok(tabs
            .pinned
            .into_iter()
            .map(|path| self.root.join(path))
            .collect())
    }

    /// Records `pinned` in order. Nothing is created until there is a pin.
    pub(crate) fn save_pinned_tabs(&self, pinned: &[PathBuf]) -> io::Result<()> {
        let path = self.dir.join(TABS_FILE);
        if pinned.is_empty() && !path.exists() {
            return Ok(());
        }
        let tabs = TabsFile {
            pinned: pinned
                .iter()
                .map(|path| path.strip_prefix(&self.root).unwrap_or(path).to_path_buf())
                .collect(),
        };
        let bytes = serde_json::to_vec_pretty(&tabs).map_err(io::Error::other)?;
        write_atomically(&path, &bytes)
    }
}

/// Creates `dir` and its parents. A new `.redox` directory gets a
/// `.gitignore` so git ignores it; an existing one is left as it is.
pub(crate) fn create_dir(dir: &Path) -> io::Result<()> {
    if dir.exists() {
        return Ok(());
    }
    fs::create_dir_all(dir)?;
    if dir.file_name() == Some(PROJECT_DIR.as_ref()) {
        fs::write(dir.join(".gitignore"), GITIGNORE)?;
    }
    Ok(())
}

/// Writes `bytes` to `path` through a temporary file beside it.
pub(crate) fn write_atomically(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let directory = path.parent().unwrap_or_else(|| Path::new("."));
    create_dir(directory)?;
    let mut temporary = tempfile::NamedTempFile::new_in(directory)?;
    temporary.write_all(bytes)?;
    temporary.flush()?;
    temporary.as_file().sync_all()?;
    temporary.persist(path).map_err(|error| error.error)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pinned_tabs_round_trip_relative_to_the_root() {
        let directory = tempfile::tempdir().unwrap();
        let project = Project::in_tree(directory.path().to_path_buf());
        let root = project.root().to_path_buf();
        // No pins, no file: nothing is created.
        project.save_pinned_tabs(&[]).unwrap();
        assert!(!root.join(PROJECT_DIR).exists());

        let outside = PathBuf::from("/elsewhere/notes.md");
        project
            .save_pinned_tabs(&[root.join("src/main.rs"), outside.clone()])
            .unwrap();
        let text = fs::read_to_string(root.join(PROJECT_DIR).join(TABS_FILE)).unwrap();
        assert!(text.contains("\"src/main.rs\""), "{text}");
        assert_eq!(
            project.load_pinned_tabs().unwrap(),
            [root.join("src/main.rs"), outside]
        );
    }

    #[test]
    fn a_new_redox_directory_is_ignored_by_git() {
        let directory = tempfile::tempdir().unwrap();
        let dot_redox = directory.path().join(PROJECT_DIR);
        create_dir(&dot_redox).unwrap();
        let ignore = dot_redox.join(".gitignore");
        assert_eq!(fs::read_to_string(&ignore).unwrap(), GITIGNORE);
        // An existing directory is left alone, even without the file.
        fs::remove_file(&ignore).unwrap();
        write_atomically(&dot_redox.join(TABS_FILE), b"{}").unwrap();
        assert!(!ignore.exists());
        // Other directories get no ignore file.
        let other = directory.path().join("state");
        create_dir(&other).unwrap();
        assert!(!other.join(".gitignore").exists());
    }

    #[test]
    fn projects_prefer_redox_then_git_and_otherwise_stay_out_of_the_tree() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        let nested = root.join("a/b");
        fs::create_dir_all(&nested).unwrap();
        let loose = Project::locate(&nested);
        assert_eq!(loose.root(), nested);
        assert!(!loose.session_path().starts_with(root), "{loose:?}");
        fs::create_dir_all(root.join(".git")).unwrap();
        assert_eq!(
            Project::locate(&nested),
            Project::in_tree(root.to_path_buf())
        );
        fs::create_dir_all(root.join("a").join(PROJECT_DIR)).unwrap();
        assert_eq!(Project::locate(&nested).root(), root.join("a"));
    }
}
