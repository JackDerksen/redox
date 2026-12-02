//! Filesystem locations and migration for editor-managed state.

use std::env;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use redox_core::{Pos, TextBuffer, UndoHistory};
use serde::{Deserialize, Serialize};

const APP_DIR: &str = "redox";
const UNDO_HISTORY_VERSION: u32 = 1;
const HASH_HEX_DIGITS: usize = u64::BITS as usize / 4;

#[derive(Deserialize)]
struct UndoHistorySnapshot {
    version: u32,
    path: String,
    content_hash: u64,
    content_len_chars: usize,
    history: UndoHistory,
}

/// Serializes exactly like `UndoHistorySnapshot`, borrowing the history.
#[derive(Serialize)]
struct UndoHistorySnapshotRef<'a> {
    version: u32,
    path: String,
    content_hash: u64,
    content_len_chars: usize,
    history: &'a UndoHistory,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct SessionSnapshot {
    pub directory: PathBuf,
    // Most recently used first, so the first entry is the active file.
    pub files: Vec<SessionFile>,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct SessionFile {
    pub path: PathBuf,
    pub cursor: Pos,
}

pub(crate) fn session_path(directory: &Path) -> PathBuf {
    state_root().join("sessions").join(format!(
        "{:0HASH_HEX_DIGITS$x}.json",
        stable_hash(directory.as_os_str().as_encoded_bytes())
    ))
}

/// Where per-directory state goes for a directory outside any project.
pub(crate) fn directory_state_dir(directory: &Path) -> PathBuf {
    state_root().join("projects").join(format!(
        "{:0HASH_HEX_DIGITS$x}",
        stable_hash(directory.as_os_str().as_encoded_bytes())
    ))
}

pub(crate) fn load_session(path: &Path) -> io::Result<Option<SessionSnapshot>> {
    match fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(io::Error::other),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

pub(crate) fn save_session(path: &Path, snapshot: &SessionSnapshot) -> io::Result<()> {
    // Visiting the dashboard or an empty buffer must not erase the previous session.
    if snapshot.files.is_empty() {
        return Ok(());
    }
    let bytes = serde_json::to_vec(snapshot).map_err(io::Error::other)?;
    crate::project::write_atomically(path, &bytes)
}

pub fn state_root() -> PathBuf {
    if let Some(root) = xdg_root("XDG_STATE_HOME") {
        return root.join(APP_DIR);
    }
    if let Some(home) = env::var_os("HOME") {
        return PathBuf::from(home).join(".local/state").join(APP_DIR);
    }
    env::current_dir()
        .unwrap_or_else(|_| PathBuf::from("."))
        .join(".local/state")
        .join(APP_DIR)
}

pub fn config_root() -> PathBuf {
    if let Some(root) = xdg_root("XDG_CONFIG_HOME") {
        return root.join(APP_DIR);
    }
    if let Some(home) = env::var_os("HOME") {
        return PathBuf::from(home).join(".config").join(APP_DIR);
    }
    env::current_dir()
        .unwrap_or_else(|_| PathBuf::from("."))
        .join(".config")
        .join(APP_DIR)
}

fn xdg_root(variable: &str) -> Option<PathBuf> {
    env::var_os(variable)
        .map(PathBuf::from)
        .filter(|path| !path.as_os_str().is_empty() && path.is_absolute())
}

pub fn pinned_files_path() -> PathBuf {
    let destination = state_root().join("pinned-files.json");
    let legacy = config_root().join("pinned_files.txt");
    let _ = migrate_path(&legacy, &destination);
    if destination.exists() || !legacy.exists() {
        destination
    } else {
        legacy
    }
}

pub fn installed_tools_path() -> PathBuf {
    let destination = state_root().join("installed-tools.json");
    let legacy = config_root().join("installed_lsps.json");
    let _ = migrate_path(&legacy, &destination);
    if destination.exists() || !legacy.exists() {
        destination
    } else {
        legacy
    }
}

pub fn undo_history_root() -> PathBuf {
    #[cfg(test)]
    {
        env::temp_dir().join(format!("redox-test-undo-history-{}", std::process::id()))
    }

    #[cfg(not(test))]
    state_root().join("undo-history")
}

pub fn load_undo_history(
    path: &Path,
    buffer: &TextBuffer,
    max_records: usize,
) -> io::Result<Option<UndoHistory>> {
    let snapshot_path = undo_history_path(path);
    let bytes = match fs::read(snapshot_path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let snapshot: UndoHistorySnapshot = serde_json::from_slice(&bytes).map_err(io::Error::other)?;
    if snapshot.version != UNDO_HISTORY_VERSION
        || snapshot.path != path.to_string_lossy()
        || snapshot.content_len_chars != buffer.len_chars()
        || snapshot.content_hash != buffer_hash(buffer)
    {
        return Ok(None);
    }

    let mut history = snapshot.history;
    if !history.prepare_after_load(max_records) {
        return Ok(None);
    }
    Ok(Some(history))
}

pub fn save_undo_history(
    path: &Path,
    buffer: &TextBuffer,
    history: &UndoHistory,
) -> io::Result<()> {
    if !history.has_edits() {
        return remove_undo_history(path);
    }

    let root = undo_history_root();
    fs::create_dir_all(&root)?;
    let snapshot = UndoHistorySnapshotRef {
        version: UNDO_HISTORY_VERSION,
        path: path.to_string_lossy().into_owned(),
        content_hash: buffer_hash(buffer),
        content_len_chars: buffer.len_chars(),
        history,
    };
    let destination = undo_history_path(path);
    let mut temporary = tempfile::NamedTempFile::new_in(root)?;
    serde_json::to_writer(&mut temporary, &snapshot).map_err(io::Error::other)?;
    temporary.flush()?;
    temporary.as_file().sync_all()?;
    temporary
        .persist(destination)
        .map_err(|error| error.error)?;
    Ok(())
}

pub fn remove_undo_history(path: &Path) -> io::Result<()> {
    match fs::remove_file(undo_history_path(path)) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

/// Write a buffer's contents to a new, owner-only file in `directory`, named after
/// the buffer and the current time. Return the file's path.
pub fn write_recovery_file(
    directory: &Path,
    display_name: &str,
    buffer: &TextBuffer,
) -> io::Result<PathBuf> {
    // File names reveal buffer names, so keep the directory owner-only as well.
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(directory)?;
        fs::set_permissions(directory, fs::Permissions::from_mode(0o700))?;
    }
    #[cfg(not(unix))]
    fs::create_dir_all(directory)?;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs());
    let mut name: String = display_name
        .chars()
        .map(|character| {
            if character.is_alphanumeric() || matches!(character, '.' | '-' | '_') {
                character
            } else {
                '_'
            }
        })
        .take(80)
        .collect();
    if name.trim_matches(['.', '_']).is_empty() {
        name = "buffer".to_string();
    }

    for attempt in 0..1000 {
        let file_name = match attempt {
            0 => format!("{stamp}-{name}"),
            _ => format!("{stamp}-{attempt}-{name}"),
        };
        let path = directory.join(file_name);
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let file = match options.open(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        };
        let mut writer = io::BufWriter::new(file);
        buffer.write_to(&mut writer)?;
        writer.flush()?;
        writer.get_ref().sync_all()?;
        return Ok(path);
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "no free recovery file name",
    ))
}

fn undo_history_path(path: &Path) -> PathBuf {
    undo_history_root().join(format!(
        "{:0HASH_HEX_DIGITS$x}.json",
        stable_hash(path.to_string_lossy().as_bytes())
    ))
}

fn stable_hash(bytes: &[u8]) -> u64 {
    stable_hash_continue(0xcbf29ce484222325u64, bytes)
}

/// FNV-1a over the buffer's chunks, equal to `stable_hash` of its text.
fn buffer_hash(buffer: &TextBuffer) -> u64 {
    buffer.chunks().fold(0xcbf29ce484222325u64, |hash, chunk| {
        stable_hash_continue(hash, chunk.as_bytes())
    })
}

fn stable_hash_continue(mut hash: u64, bytes: &[u8]) -> u64 {
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

/// Move every known legacy state entry out of the user configuration directory.
pub fn migrate_legacy_state() -> io::Result<()> {
    fs::create_dir_all(state_root())?;
    migrate_path(
        &config_root().join("pinned_files.txt"),
        &state_root().join("pinned-files.json"),
    )?;
    migrate_path(
        &config_root().join("installed_lsps.json"),
        &state_root().join("installed-tools.json"),
    )?;
    migrate_path(
        &config_root().join("undo-tree"),
        &state_root().join("undo-history"),
    )?;
    migrate_path(
        &config_root().join("lsp.json"),
        &state_root().join("legacy/lsp.json"),
    )
}

fn migrate_path(source: &Path, destination: &Path) -> io::Result<()> {
    if !source.exists() || destination.exists() {
        return Ok(());
    }
    let parent = destination
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;
    let migration_lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(parent.join(".redox-migration.lock"))?;
    migration_lock.lock()?;

    if !source.exists() || destination.exists() {
        return Ok(());
    }
    match rename_noreplace(source, destination) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        Err(_) => {
            let name = destination
                .file_name()
                .map(|name| name.to_string_lossy())
                .unwrap_or_else(|| "state".into());
            let prefix = format!(".{name}.migration-{}-", std::process::id());
            let staging = tempfile::Builder::new()
                .prefix(&prefix)
                .tempdir_in(parent)?;
            let temporary = staging.path().join("data");
            let source_is_dir = source.is_dir();
            if source_is_dir {
                copy_directory(source, &temporary)?;
            } else {
                fs::copy(source, &temporary)?;
            }
            match rename_noreplace(&temporary, destination) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => return Ok(()),
                Err(error) => return Err(error),
            }
            if source_is_dir {
                fs::remove_dir_all(source)
            } else {
                fs::remove_file(source)
            }
        }
    }
}

#[cfg(any(
    target_vendor = "apple",
    target_os = "linux",
    target_os = "android",
    target_os = "redox"
))]
fn rename_noreplace(source: &Path, destination: &Path) -> io::Result<()> {
    rustix::fs::renameat_with(
        rustix::fs::CWD,
        source,
        rustix::fs::CWD,
        destination,
        rustix::fs::RenameFlags::NOREPLACE,
    )
    .map_err(Into::into)
}

#[cfg(target_os = "windows")]
fn rename_noreplace(source: &Path, destination: &Path) -> io::Result<()> {
    fs::rename(source, destination)
}

#[cfg(not(any(
    target_vendor = "apple",
    target_os = "linux",
    target_os = "android",
    target_os = "redox",
    target_os = "windows"
)))]
fn rename_noreplace(_source: &Path, _destination: &Path) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "atomic no-replace rename is unsupported on this platform",
    ))
}

fn copy_directory(source: &Path, destination: &Path) -> io::Result<()> {
    fs::create_dir_all(destination)?;
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let source_path = entry.path();
        let destination_path = destination.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_directory(&source_path, &destination_path)?;
        } else {
            fs::copy(source_path, destination_path)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn undo_snapshots_hash_chunks_and_borrow_history_compatibly() {
        let buffer = TextBuffer::from_text(&"chunked text \u{e9}\n".repeat(4_000));
        assert!(buffer.chunks().nth(1).is_some());
        assert_eq!(
            buffer_hash(&buffer),
            stable_hash(buffer.to_string().as_bytes())
        );

        let mut history = UndoHistory::default();
        let mut edited = buffer.clone();
        let checkpoint = history.checkpoint(edited.clone(), redox_core::Pos::zero());
        edited.insert(redox_core::Pos::zero(), "x");
        assert!(history.record_if_changed(checkpoint, &edited, redox_core::Pos::zero()));
        let json = serde_json::to_string(&UndoHistorySnapshotRef {
            version: UNDO_HISTORY_VERSION,
            path: "a.rs".into(),
            content_hash: buffer_hash(&edited),
            content_len_chars: edited.len_chars(),
            history: &history,
        })
        .unwrap();
        let loaded: UndoHistorySnapshot = serde_json::from_str(&json).unwrap();
        assert_eq!(loaded.content_hash, buffer_hash(&edited));
        assert_eq!(
            loaded.history.tree_entries().len(),
            history.tree_entries().len()
        );
    }

    // I changed the naming convention for these, so just in case...
    #[test]
    fn legacy_entries_move_to_kebab_case_state_paths() {
        let _lock = crate::app::state::global_test_state_lock()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = env::temp_dir().join(format!("redox_storage_test_{nonce}"));
        let config = root.join("config");
        let state = root.join("state");
        let previous_config = env::var_os("XDG_CONFIG_HOME");
        let previous_state = env::var_os("XDG_STATE_HOME");
        unsafe {
            env::set_var("XDG_CONFIG_HOME", &config);
            env::set_var("XDG_STATE_HOME", &state);
        }
        let legacy_root = config.join(APP_DIR);
        fs::create_dir_all(legacy_root.join("undo-tree")).unwrap();
        fs::write(legacy_root.join("pinned_files.txt"), "[]").unwrap();
        fs::write(legacy_root.join("installed_lsps.json"), "[]").unwrap();
        fs::write(legacy_root.join("lsp.json"), "{}").unwrap();
        fs::write(legacy_root.join("undo-tree/history.rut"), "history").unwrap();

        migrate_legacy_state().unwrap();

        let migrated = state.join(APP_DIR);
        assert!(migrated.join("pinned-files.json").is_file());
        assert!(migrated.join("installed-tools.json").is_file());
        assert!(migrated.join("legacy/lsp.json").is_file());
        assert!(migrated.join("undo-history/history.rut").is_file());
        assert!(!legacy_root.join("pinned_files.txt").exists());
        assert!(!legacy_root.join("installed_lsps.json").exists());
        assert!(!legacy_root.join("lsp.json").exists());
        assert!(!legacy_root.join("undo-tree").exists());

        unsafe {
            match previous_config {
                Some(value) => env::set_var("XDG_CONFIG_HOME", value),
                None => env::remove_var("XDG_CONFIG_HOME"),
            }
            match previous_state {
                Some(value) => env::set_var("XDG_STATE_HOME", value),
                None => env::remove_var("XDG_STATE_HOME"),
            }
        }
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn recovery_files_are_private_unique_and_safely_named() {
        let directory = tempfile::tempdir().unwrap();
        let buffer = TextBuffer::from_text("secret draft\n");

        let first = write_recovery_file(directory.path(), "../src/main.rs", &buffer).unwrap();
        let second = write_recovery_file(directory.path(), "../src/main.rs", &buffer).unwrap();
        let unnamed = write_recovery_file(directory.path(), "..", &buffer).unwrap();

        assert_ne!(first, second);
        for path in [&first, &second, &unnamed] {
            assert_eq!(path.parent(), Some(directory.path()));
            assert_eq!(fs::read_to_string(path).unwrap(), "secret draft\n");
        }
        let name = first.file_name().unwrap().to_string_lossy();
        assert!(name.ends_with("-.._src_main.rs"), "{name}");
        assert!(unnamed.to_string_lossy().ends_with("-buffer"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&first), 0o600);
            assert_eq!(mode(directory.path()), 0o700);

            // An existing, more permissive directory is tightened too.
            let shared = directory.path().join("shared");
            fs::create_dir(&shared).unwrap();
            fs::set_permissions(&shared, fs::Permissions::from_mode(0o755)).unwrap();
            write_recovery_file(&shared, "notes", &buffer).unwrap();
            assert_eq!(mode(&shared), 0o700);
        }
    }
}
