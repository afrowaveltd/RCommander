//! Headless directory picker state shared by desktop views.
//!
//! Disk reads happen only in [`list_directory`], which callers run on a worker
//! thread. [`DirPickerState`] owns navigation history, the selection, the
//! in-memory cache and stale-result fencing; rendering never touches the disk.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Cached folder contents are reused while younger than this.
pub const CACHE_TTL: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DirPickerError {
    NotFound,
    NotDirectory,
    PermissionDenied,
    Unavailable,
    Io,
    InvalidPath,
    InvalidName,
    AlreadyExists,
    CreateFailed,
}

impl DirPickerError {
    /// Stable localization key (EN/CS/AR packs).
    pub fn key(self) -> &'static str {
        match self {
            DirPickerError::NotFound => "dir.picker.err.not_found",
            DirPickerError::NotDirectory => "dir.picker.err.not_directory",
            DirPickerError::PermissionDenied => "dir.picker.err.permission",
            DirPickerError::Unavailable => "dir.picker.err.unavailable",
            DirPickerError::Io => "dir.picker.err.io",
            DirPickerError::InvalidPath => "dir.picker.err.invalid_path",
            DirPickerError::InvalidName => "dir.picker.err.invalid_name",
            DirPickerError::AlreadyExists => "dir.picker.err.exists",
            DirPickerError::CreateFailed => "dir.picker.err.create",
        }
    }
}

pub fn map_io_error(error: &std::io::Error) -> DirPickerError {
    match error.kind() {
        std::io::ErrorKind::NotFound => DirPickerError::NotFound,
        std::io::ErrorKind::NotADirectory => DirPickerError::NotDirectory,
        std::io::ErrorKind::PermissionDenied => DirPickerError::PermissionDenied,
        std::io::ErrorKind::AlreadyExists => DirPickerError::AlreadyExists,
        _ => DirPickerError::Io,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirEntryInfo {
    pub name: String,
    pub path: PathBuf,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirListing {
    pub path: PathBuf,
    pub entries: Vec<DirEntryInfo>,
    pub free_bytes: Option<u64>,
    pub total_bytes: Option<u64>,
    pub writable: bool,
}

/// Read one folder off the caller's thread. Only subdirectories are returned,
/// sorted case-insensitively with a deterministic tie break. Paths are kept as
/// `PathBuf` (not lossy strings) so spaces, Unicode and long paths survive.
pub fn list_directory(path: &Path) -> Result<DirListing, DirPickerError> {
    if path.as_os_str().is_empty() {
        return Err(DirPickerError::Unavailable);
    }
    let metadata = std::fs::metadata(path).map_err(|error| map_io_error(&error))?;
    if !metadata.is_dir() {
        return Err(DirPickerError::NotDirectory);
    }
    let mut entries = Vec::new();
    for entry in std::fs::read_dir(path).map_err(|error| map_io_error(&error))? {
        let Ok(entry) = entry else { continue };
        let entry_path = entry.path();
        if !entry_path.is_dir() {
            continue;
        }
        entries.push(DirEntryInfo {
            name: entry.file_name().to_string_lossy().into_owned(),
            path: entry_path,
        });
    }
    entries.sort_by(|left, right| {
        let left_key = left.name.to_lowercase();
        let right_key = right.name.to_lowercase();
        left_key
            .cmp(&right_key)
            .then_with(|| left.name.cmp(&right.name))
    });
    let space = crate::drive::free_space(path);
    Ok(DirListing {
        path: path.to_path_buf(),
        entries,
        free_bytes: space.map(|value| value.available),
        total_bytes: space.map(|value| value.total),
        writable: directory_writable(&metadata),
    })
}

fn directory_writable(metadata: &std::fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode() & 0o222 != 0
    }
    #[cfg(not(unix))]
    {
        !metadata.permissions().readonly()
    }
}

/// Display text for a path without the Windows verbatim prefix.
pub fn display_path(path: &Path) -> String {
    let text = path.to_string_lossy();
    #[cfg(windows)]
    {
        if let Some(stripped) = text.strip_prefix(r"\\?\") {
            return stripped.to_string();
        }
    }
    text.into_owned()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoadRequest {
    pub id: u64,
    pub path: PathBuf,
}

/// Pure navigation/caching state for one picker. The caller performs each
/// [`LoadRequest`] asynchronously and reports it via [`DirPickerState::finish`].
#[derive(Clone, Debug)]
pub struct DirPickerState {
    current: PathBuf,
    path_input: String,
    listing: Option<DirListing>,
    error: Option<DirPickerError>,
    loading: bool,
    request_id: u64,
    selected: usize,
    back: Vec<PathBuf>,
    forward: Vec<PathBuf>,
    favorites: Vec<PathBuf>,
    cache: HashMap<PathBuf, (DirListing, Instant)>,
}

impl DirPickerState {
    pub fn new(initial: PathBuf, favorites: Vec<PathBuf>) -> Self {
        let current = normalize_absolute(&initial);
        let path_input = display_path(&current);
        Self {
            current,
            path_input,
            listing: None,
            error: None,
            loading: false,
            request_id: 0,
            selected: 0,
            back: Vec::new(),
            forward: Vec::new(),
            favorites,
            cache: HashMap::new(),
        }
    }

    pub fn current(&self) -> &Path {
        &self.current
    }

    pub fn path_input(&self) -> &str {
        &self.path_input
    }

    pub fn path_input_mut(&mut self) -> &mut String {
        &mut self.path_input
    }

    pub fn set_path_input(&mut self, value: String) {
        self.path_input = value;
    }

    pub fn listing(&self) -> Option<&DirListing> {
        self.listing.as_ref()
    }

    pub fn error(&self) -> Option<DirPickerError> {
        self.error
    }

    pub fn is_loading(&self) -> bool {
        self.loading
    }

    /// Record a typed error (for example from creating a folder) without
    /// discarding the folder currently shown.
    pub fn set_error(&mut self, error: DirPickerError) {
        self.error = Some(error);
    }

    /// Stop waiting for a worker whose channel disappeared unexpectedly.
    pub fn fail_loading(&mut self, error: DirPickerError) {
        if self.loading {
            self.loading = false;
            self.error = Some(error);
        }
    }

    pub fn selected_index(&self) -> usize {
        self.selected
    }

    pub fn can_go_back(&self) -> bool {
        !self.back.is_empty()
    }

    pub fn can_go_forward(&self) -> bool {
        !self.forward.is_empty()
    }

    pub fn can_go_up(&self) -> bool {
        self.current
            .parent()
            .is_some_and(|parent| parent != self.current)
    }

    pub fn favorites(&self) -> &[PathBuf] {
        &self.favorites
    }

    pub fn is_favorite(&self, path: &Path) -> bool {
        let path = normalize_absolute(path);
        self.favorites
            .iter()
            .any(|favorite| normalize_absolute(favorite) == path)
    }

    /// Add or remove a favorite; returns true when it was added.
    pub fn toggle_favorite(&mut self, path: &Path) -> bool {
        let path = normalize_absolute(path);
        if let Some(index) = self
            .favorites
            .iter()
            .position(|favorite| normalize_absolute(favorite) == path)
        {
            self.favorites.remove(index);
            false
        } else {
            self.favorites.push(path);
            true
        }
    }

    pub fn add_favorite(&mut self, path: PathBuf) -> bool {
        if self.is_favorite(&path) {
            return false;
        }
        self.favorites.push(normalize_absolute(&path));
        true
    }

    pub fn remove_favorite(&mut self, path: &Path) -> bool {
        let path = normalize_absolute(path);
        let before = self.favorites.len();
        self.favorites
            .retain(|favorite| normalize_absolute(favorite) != path);
        self.favorites.len() != before
    }

    /// First load for a freshly created picker (no history entry, no cache).
    pub fn open(&mut self) -> Option<LoadRequest> {
        self.start_load(self.current.clone())
    }

    /// Go to `path`, recording the previous folder in the back history.
    pub fn navigate(&mut self, path: PathBuf) -> Option<LoadRequest> {
        let path = normalize_absolute(&path);
        if path != self.current {
            if !self.current.as_os_str().is_empty() {
                self.back.push(self.current.clone());
            }
            self.forward.clear();
        }
        self.start_load(path)
    }

    pub fn back(&mut self) -> Option<LoadRequest> {
        let previous = self.back.pop()?;
        self.forward.push(self.current.clone());
        self.start_load(previous)
    }

    pub fn forward(&mut self) -> Option<LoadRequest> {
        let next = self.forward.pop()?;
        self.back.push(self.current.clone());
        self.start_load(next)
    }

    pub fn up(&mut self) -> Option<LoadRequest> {
        let parent = self.current.parent()?.to_path_buf();
        if parent == self.current {
            return None;
        }
        self.navigate(parent)
    }

    /// Re-read the current folder, ignoring any cached copy.
    pub fn refresh(&mut self) -> Option<LoadRequest> {
        let current = self.current.clone();
        self.cache.remove(&current);
        self.start_load(current)
    }

    pub fn invalidate(&mut self, path: &Path) {
        self.cache.remove(&normalize_absolute(path));
    }

    pub fn invalidate_all(&mut self) {
        self.cache.clear();
    }

    fn start_load(&mut self, path: PathBuf) -> Option<LoadRequest> {
        self.current = path;
        self.path_input = display_path(&self.current);
        self.error = None;
        self.selected = 0;
        let cached = self
            .cache
            .get(&self.current)
            .filter(|(_, at)| at.elapsed() <= CACHE_TTL)
            .map(|(listing, _)| listing.clone());
        if let Some(listing) = cached {
            self.listing = Some(listing);
            self.loading = false;
            return None;
        }
        self.listing = None;
        self.request_id = self.request_id.wrapping_add(1);
        self.loading = true;
        Some(LoadRequest {
            id: self.request_id,
            path: self.current.clone(),
        })
    }

    /// Apply a worker result, ignoring results from superseded requests.
    pub fn finish(&mut self, id: u64, result: Result<DirListing, DirPickerError>) {
        if id != self.request_id {
            return;
        }
        self.loading = false;
        match result {
            Ok(listing) => {
                self.selected = self.selected.min(listing.entries.len().saturating_sub(1));
                self.error = None;
                self.cache
                    .insert(listing.path.clone(), (listing.clone(), Instant::now()));
                self.listing = Some(listing);
            }
            Err(error) => {
                self.error = Some(error);
                self.listing = None;
            }
        }
    }

    /// Navigate to the raw text typed or pasted into the path field.
    pub fn navigate_input(&mut self) -> Result<Option<LoadRequest>, DirPickerError> {
        let raw = self.path_input.trim().trim_matches('"').trim();
        if raw.is_empty() {
            return Err(DirPickerError::InvalidPath);
        }
        let expanded = crate::drive::expand_home(raw);
        let path = if expanded.is_absolute() {
            expanded
        } else {
            self.current.join(expanded)
        };
        Ok(self.navigate(path))
    }

    /// Create one new subfolder under the current folder and enter it.
    pub fn create_directory(&mut self, name: &str) -> Result<Option<LoadRequest>, DirPickerError> {
        let name = name.trim();
        if !valid_folder_name(name) {
            return Err(DirPickerError::InvalidName);
        }
        let target = self.current.join(name);
        if target.exists() {
            return Err(DirPickerError::AlreadyExists);
        }
        std::fs::create_dir(&target).map_err(|error| match error.kind() {
            std::io::ErrorKind::PermissionDenied => DirPickerError::PermissionDenied,
            std::io::ErrorKind::AlreadyExists => DirPickerError::AlreadyExists,
            _ => DirPickerError::CreateFailed,
        })?;
        self.invalidate(&self.current.clone());
        Ok(self.navigate(target))
    }

    pub fn entries(&self) -> &[DirEntryInfo] {
        self.listing
            .as_ref()
            .map(|listing| listing.entries.as_slice())
            .unwrap_or_default()
    }

    pub fn selected_entry(&self) -> Option<&DirEntryInfo> {
        self.entries().get(self.selected)
    }

    pub fn select(&mut self, index: usize) {
        let len = self.entries().len();
        self.selected = index.min(len.saturating_sub(1));
    }

    pub fn move_selection(&mut self, delta: isize) {
        let len = self.entries().len();
        if len == 0 {
            self.selected = 0;
            return;
        }
        let next = self.selected as isize + delta;
        self.selected = next.clamp(0, len as isize - 1) as usize;
    }

    pub fn activate_selected(&mut self) -> Option<LoadRequest> {
        let path = self.selected_entry()?.path.clone();
        self.navigate(path)
    }
}

fn normalize_absolute(path: &Path) -> PathBuf {
    if path.as_os_str().is_empty() {
        return path.to_path_buf();
    }
    std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf())
}

/// A folder name must be one safe path component on Linux, macOS and Windows.
pub fn valid_folder_name(name: &str) -> bool {
    if name.is_empty() || name == "." || name == ".." {
        return false;
    }
    if name.ends_with(' ') || name.ends_with('.') {
        return false;
    }
    !name.chars().any(|character| {
        character == '/'
            || character == '\\'
            || character == '\0'
            || character.is_control()
            || matches!(character, '<' | '>' | ':' | '"' | '|' | '?' | '*')
    })
}

/// Standard favorite locations that exist on this machine.
pub fn standard_favorites() -> Vec<PathBuf> {
    let mut favorites = Vec::new();
    if let Some(home) = crate::drive::home_dir() {
        favorites.push(home.clone());
        for name in ["Desktop", "Documents", "Downloads"] {
            let candidate = home.join(name);
            if candidate.is_dir() {
                favorites.push(candidate);
            }
        }
    }
    if cfg!(windows) {
        // Drives are offered separately in the picker.
    } else if Path::new("/").is_dir() && !favorites.iter().any(|path| path == Path::new("/")) {
        favorites.push(PathBuf::from("/"));
    }
    favorites
}

#[cfg(test)]
mod tests {
    use super::*;

    fn finish_pending(state: &mut DirPickerState, request: LoadRequest) {
        let result = list_directory(&request.path);
        state.finish(request.id, result);
    }

    #[test]
    fn lists_only_folders_sorted_with_spaces_unicode_and_long_names() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("Beta")).unwrap();
        std::fs::create_dir_all(root.join("alpha")).unwrap();
        std::fs::create_dir_all(root.join("space folder")).unwrap();
        std::fs::create_dir_all(root.join("český adresář")).unwrap();
        let long_name = "dlouhý-".to_string() + &"x".repeat(180);
        std::fs::create_dir_all(root.join(&long_name)).unwrap();
        std::fs::write(root.join("note.txt"), b"file").unwrap();

        let listing = list_directory(root).unwrap();
        let names: Vec<&str> = listing.entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "alpha",
                "Beta",
                long_name.as_str(),
                "space folder",
                "český adresář"
            ]
        );
        assert!(listing.free_bytes.is_some());
        assert!(listing.total_bytes.is_some());
        assert!(listing.writable);
        assert!(listing.entries[0].path.is_absolute());
    }

    #[test]
    fn missing_file_and_unreadable_paths_map_to_typed_errors() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            list_directory(&dir.path().join("missing")),
            Err(DirPickerError::NotFound)
        );
        let file = dir.path().join("file.txt");
        std::fs::write(&file, b"x").unwrap();
        assert_eq!(list_directory(&file), Err(DirPickerError::NotDirectory));
        assert_eq!(
            list_directory(Path::new("")),
            Err(DirPickerError::Unavailable)
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let locked = dir.path().join("locked");
            std::fs::create_dir_all(&locked).unwrap();
            std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
            let result = list_directory(&locked);
            let is_root = unsafe { libc_geteuid() } == 0;
            if !is_root {
                assert_eq!(result, Err(DirPickerError::PermissionDenied));
            }
            let _ = std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755));
        }
    }

    #[cfg(unix)]
    unsafe extern "C" {
        #[link_name = "geteuid"]
        fn libc_geteuid() -> u32;
    }

    #[test]
    fn history_cache_invalidation_and_stale_results_are_fenced() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let a = root.join("A");
        let b = a.join("B");
        let c = root.join("C");
        std::fs::create_dir_all(&b).unwrap();
        std::fs::create_dir_all(&c).unwrap();

        let mut state = DirPickerState::new(a.clone(), Vec::new());
        let request = state.open().unwrap();
        assert!(state.is_loading());
        finish_pending(&mut state, request);
        assert!(!state.is_loading());
        assert!(state.error().is_none());
        assert_eq!(state.entries().len(), 1);
        assert_eq!(state.entries()[0].name, "B");

        let request = state.navigate(b.clone()).unwrap();
        finish_pending(&mut state, request);
        assert_eq!(state.current(), b.as_path());
        let request = state.navigate(c.clone()).unwrap();
        finish_pending(&mut state, request);
        assert_eq!(state.current(), c.as_path());

        let request = state.back();
        if let Some(request) = request {
            finish_pending(&mut state, request);
        }
        assert_eq!(state.current(), b.as_path());
        let request = state.back();
        if let Some(request) = request {
            finish_pending(&mut state, request);
        }
        assert_eq!(state.current(), a.as_path());
        // Cached folder navigation does not issue a disk request.
        let request = state.forward();
        assert!(request.is_none());
        assert_eq!(state.current(), b.as_path());
        assert!(!state.is_loading());
        assert_eq!(state.entries().len(), 0);

        // Navigating away truncates the forward stack.
        let request = state.navigate(a.clone());
        assert!(request.is_none());
        assert!(!state.can_go_forward());
        assert!(state.can_go_back());

        // Invalidation forces a fresh read.
        state.invalidate(&a);
        let request = state.refresh().unwrap();
        finish_pending(&mut state, request);

        // A stale result cannot replace the current folder or clear loading.
        state.invalidate(&b);
        state.invalidate(&c);
        let first = state.navigate(b.clone()).unwrap();
        let second = state.navigate(c.clone()).unwrap();
        let stale = list_directory(&b).unwrap();
        state.finish(first.id, Ok(stale));
        assert_eq!(state.current(), c.as_path());
        assert!(state.is_loading());
        assert!(state.listing().is_none());
        finish_pending(&mut state, second);
        assert_eq!(state.current(), c.as_path());
        assert!(!state.is_loading());
        assert!(state.listing().is_some());
    }

    #[test]
    fn typed_input_handles_quotes_spaces_unicode_relative_and_empty() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let folder = root.join("sub folder").join("česká složka");
        std::fs::create_dir_all(&folder).unwrap();
        let mut state = DirPickerState::new(root.to_path_buf(), Vec::new());

        state.set_path_input(format!("  \"{}\"  ", folder.display()));
        let request = state.navigate_input().unwrap().unwrap();
        assert_eq!(request.path, folder);
        finish_pending(&mut state, request);

        state.set_path_input(root.display().to_string());
        let request = state.navigate_input().unwrap().unwrap();
        finish_pending(&mut state, request);
        assert_eq!(state.current(), root);
        state.set_path_input("sub folder/česká složka".into());
        let request = state.navigate_input().unwrap();
        assert!(request.is_none());
        assert_eq!(state.current(), folder.as_path());

        state.set_path_input("   ".into());
        assert_eq!(state.navigate_input(), Err(DirPickerError::InvalidPath));

        state.set_path_input(folder.join("missing").display().to_string());
        let request = state.navigate_input().unwrap().unwrap();
        state.finish(request.id, list_directory(&request.path));
        assert_eq!(state.error(), Some(DirPickerError::NotFound));
        assert!(state.listing().is_none());
    }

    #[test]
    fn new_folder_name_is_validated_and_creation_enters_it() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let mut state = DirPickerState::new(root.to_path_buf(), Vec::new());
        for bad in ["", ".", "..", "../evil", "a/b", "a\\b", "bad:name"] {
            assert_eq!(
                state.create_directory(bad),
                Err(DirPickerError::InvalidName),
                "{bad:?}"
            );
        }
        let request = state.create_directory("nová složka").unwrap().unwrap();
        assert!(root.join("nová složka").is_dir());
        finish_pending(&mut state, request);
        assert_eq!(state.current(), root.join("nová složka").as_path());

        let back = state.back().unwrap();
        finish_pending(&mut state, back);
        assert_eq!(state.current(), root);
        assert_eq!(
            state.create_directory("nová složka"),
            Err(DirPickerError::AlreadyExists)
        );
    }

    #[test]
    fn selection_and_favorites_are_bounded_and_deduplicated() {
        let dir = tempfile::tempdir().unwrap();
        let listing = DirListing {
            path: dir.path().to_path_buf(),
            entries: vec![
                DirEntryInfo {
                    name: "one".into(),
                    path: dir.path().join("one"),
                },
                DirEntryInfo {
                    name: "two".into(),
                    path: dir.path().join("two"),
                },
            ],
            free_bytes: Some(10),
            total_bytes: Some(20),
            writable: true,
        };
        let mut state = DirPickerState::new(dir.path().to_path_buf(), Vec::new());
        let request = state.open().unwrap();
        state.finish(request.id, Ok(listing));
        state.move_selection(1);
        assert_eq!(state.selected_index(), 1);
        state.move_selection(5);
        assert_eq!(state.selected_index(), 1);
        state.move_selection(-9);
        assert_eq!(state.selected_index(), 0);
        assert_eq!(state.selected_entry().unwrap().name, "one");

        assert!(state.toggle_favorite(dir.path()));
        assert!(state.is_favorite(dir.path()));
        assert!(!state.toggle_favorite(dir.path()));
        assert!(!state.is_favorite(dir.path()));
        assert!(state.add_favorite(dir.path().to_path_buf()));
        assert!(!state.add_favorite(dir.path().to_path_buf()));
        assert_eq!(state.favorites().len(), 1);
    }
}
