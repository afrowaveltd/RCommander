//! Bounded, deterministic directory inventory for explicit documentation requests.
//!
//! A user who asks for documentation of a directory needs to know what is *there* before
//! any model is involved. This service answers that question with filesystem metadata
//! only: no inference, no network, no content reads. It is deliberately boring, so that
//! the report a language model later reasons about is a measurement rather than a guess.
//!
//! Three properties are load-bearing:
//!
//! 1. **Bounded.** Depth, entry count, total bytes and elapsed time all have explicit
//!    limits. Reaching one does not fail the inventory: it stops the walk and says so, so
//!    the caller can report partial coverage instead of pretending to a full review.
//! 2. **Rooted.** Traversal never leaves the authorized root. Symbolic links are recorded
//!    and never followed, and a resolved path must still be inside the root.
//! 3. **Deterministic.** Children are visited in one documented order, so the same tree
//!    produces the same report on every run and on every platform.

use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};

/// Default bounds. A caller may lower any of them; nothing is unbounded.
pub const DEFAULT_MAX_DEPTH: usize = 3;
pub const DEFAULT_MAX_ENTRIES: usize = 500;
pub const DEFAULT_MAX_BYTES: u64 = 32 * 1024 * 1024;
pub const DEFAULT_MAX_DURATION: Duration = Duration::from_secs(20);

/// A file name whose bytes may be shown to the owner and to a model.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A regular file.
    File,
    /// A directory that was visited.
    Directory,
    /// A symbolic link or a junction: recorded, never followed.
    Link,
    /// Something that is not a file, directory or link — a socket, a device, a fifo.
    Unsupported,
}

impl Kind {
    pub fn key(self) -> &'static str {
        match self {
            Kind::File => "inventory.kind.file",
            Kind::Directory => "inventory.kind.directory",
            Kind::Link => "inventory.kind.link",
            Kind::Unsupported => "inventory.kind.unsupported",
        }
    }
}

/// Why an entry was not inspected.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Excluded {
    /// The name matched a caller-supplied exclusion.
    Excluded(&'static str),
    /// The entry is beyond the requested depth.
    TooDeep,
    /// The entry count limit was reached before this entry.
    CountLimit,
    /// The byte budget was reached before this entry.
    ByteLimit,
    /// The deadline was reached before this entry.
    TimeLimit,
    /// The entry is a link and links are never followed.
    NotFollowed,
    /// The filesystem refused to describe it.
    Inaccessible(String),
}

impl Excluded {
    pub fn key(&self) -> &'static str {
        match self {
            Excluded::Excluded(_) => "inventory.excluded.filter",
            Excluded::TooDeep => "inventory.excluded.depth",
            Excluded::CountLimit => "inventory.excluded.count",
            Excluded::ByteLimit => "inventory.excluded.bytes",
            Excluded::TimeLimit => "inventory.excluded.time",
            Excluded::NotFollowed => "inventory.excluded.link",
            Excluded::Inaccessible(_) => "inventory.excluded.inaccessible",
        }
    }

    /// A stable identifier for the exclusion reason, used in the report header.
    pub fn name(&self) -> &str {
        match self {
            Excluded::Excluded(name) => name,
            Excluded::TooDeep => "depth",
            Excluded::CountLimit => "count",
            Excluded::ByteLimit => "bytes",
            Excluded::TimeLimit => "time",
            Excluded::NotFollowed => "link",
            Excluded::Inaccessible(_) => "inaccessible",
        }
    }

    /// The operating system's words, when there are any.
    pub fn detail(&self) -> Option<&str> {
        match self {
            Excluded::Inaccessible(reason) => Some(reason),
            _ => None,
        }
    }
}

/// One entry the inventory saw.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    /// Path relative to the root, using the platform separator as discovered.
    pub relative: PathBuf,
    /// Depth below the root: a direct child is 1.
    pub depth: usize,
    pub kind: Kind,
    /// Size in bytes for a regular file, zero otherwise.
    pub bytes: u64,
    /// Why this entry contributes nothing, when it does not.
    pub excluded: Option<Excluded>,
}

impl Entry {
    /// True when this entry is a regular file that may be read.
    pub fn is_readable_file(&self) -> bool {
        self.kind == Kind::File && self.excluded.is_none()
    }
}

/// What stopped the walk before the tree was exhausted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stopped {
    /// Depth, count, bytes or time ended it. The report says which through the entries.
    Limit,
    /// The caller cancelled.
    Cancelled,
}

/// The bounds a caller asked for.
#[derive(Clone, Debug)]
pub struct Bounds {
    pub max_depth: usize,
    pub max_entries: usize,
    pub max_bytes: u64,
    pub max_duration: Duration,
}

impl Default for Bounds {
    fn default() -> Self {
        Self {
            max_depth: DEFAULT_MAX_DEPTH,
            max_entries: DEFAULT_MAX_ENTRIES,
            max_bytes: DEFAULT_MAX_BYTES,
            max_duration: DEFAULT_MAX_DURATION,
        }
    }
}

impl Bounds {
    /// Refuse a nonsensical bound instead of silently clamping it.
    pub fn validate(&self) -> Result<(), String> {
        if self.max_depth == 0 {
            return Err("inventory.bounds.depth".into());
        }
        if self.max_entries == 0 {
            return Err("inventory.bounds.entries".into());
        }
        if self.max_bytes == 0 {
            return Err("inventory.bounds.bytes".into());
        }
        if self.max_duration.is_zero() {
            return Err("inventory.bounds.duration".into());
        }
        Ok(())
    }
}

/// A filter over file names.
#[derive(Clone, Debug, Default)]
pub struct Filters {
    /// Only these extensions (lower-case, without the dot) are regular files of interest.
    /// Empty means every extension.
    pub extensions: Vec<String>,
    /// Names or suffixes never visited. A directory matching one is not descended into.
    pub exclusions: Vec<String>,
}

impl Filters {
    /// The name of the exclusion that matched, if any.
    fn exclusion_for(&self, name: &str) -> Option<&'static str> {
        for pattern in &self.exclusions {
            let matched = name.eq_ignore_ascii_case(pattern)
                || (pattern.starts_with('*') && name.to_ascii_lowercase().ends_with(&pattern[1..]));
            if matched {
                return Some("exclusion");
            }
        }
        None
    }

    fn accepts_extension(&self, path: &Path) -> bool {
        if self.extensions.is_empty() {
            return true;
        }
        path.extension()
            .map(|extension| extension.to_string_lossy().to_ascii_lowercase())
            .is_some_and(|extension| self.extensions.contains(&extension))
    }
}

/// Progress the walk reports, so a caller can show something other than a frozen window.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Progress {
    pub visited: usize,
    pub files: usize,
    pub bytes: u64,
    /// The deepest directory currently being listed, relative to the root.
    pub current: PathBuf,
}

/// The finished measurement of one directory.
#[derive(Clone, Debug)]
pub struct Inventory {
    /// The root as the caller named it.
    pub root: PathBuf,
    /// The canonical root used for containment checks.
    resolved_root: PathBuf,
    pub entries: Vec<Entry>,
    /// How many paths the policy's deny list kept out of the walk.
    ///
    /// They are not entries: an entry names a path, and the names are what the owner chose not to
    /// share. A measurement that listed them with `excluded: …` would disclose inside one report
    /// exactly what the deny list exists to withhold, so the count is all a caller gets.
    pub denied: usize,
    pub stopped: Option<Stopped>,
    /// True when every reachable entry inside the bounds was described.
    pub complete: bool,
    pub bounds: Bounds,
    pub filters: Filters,
    /// Directories that could not be listed at all, with the reason.
    pub unreadable_directories: Vec<(PathBuf, String)>,
}

impl Inventory {
    /// Every entry that was described successfully, regardless of kind.
    pub fn described(&self) -> impl Iterator<Item = &Entry> {
        self.entries.iter().filter(|entry| entry.excluded.is_none())
    }

    /// Regular files the caller may read, outside every exclusion.
    pub fn candidates(&self) -> impl Iterator<Item = &Entry> {
        self.entries.iter().filter(|entry| entry.is_readable_file())
    }

    /// Entries that contribute nothing, with their reason.
    pub fn excluded(&self) -> impl Iterator<Item = &Entry> {
        self.entries.iter().filter(|entry| entry.excluded.is_some())
    }

    /// Total size of the readable candidates.
    pub fn candidate_bytes(&self) -> u64 {
        self.candidates().map(|entry| entry.bytes).sum()
    }

    /// One line per exclusion reason, for the report header.
    pub fn exclusion_summary(&self) -> Vec<(&'static str, usize)> {
        let mut counts: Vec<(&'static str, usize)> = Vec::new();
        for entry in self.excluded() {
            if let Some(excluded) = &entry.excluded {
                let key = excluded.key();
                match counts.iter_mut().find(|(existing, _)| *existing == key) {
                    Some((_, count)) => *count += 1,
                    None => counts.push((key, 1)),
                }
            }
        }
        counts
    }

    /// A deterministic, human- and model-readable statement of what was measured.
    ///
    /// This is the *verified* part of a directory document. It contains only facts the
    /// filesystem reported plus the bounds that were applied; nothing here is inferred, and
    /// the wording says plainly what was not looked at.
    pub fn report(&self) -> String {
        let files = self
            .entries
            .iter()
            .filter(|entry| entry.kind == Kind::File)
            .count();
        let directories = self
            .entries
            .iter()
            .filter(|entry| entry.kind == Kind::Directory)
            .count();
        let links = self
            .entries
            .iter()
            .filter(|entry| entry.kind == Kind::Link)
            .count();
        let unsupported = self
            .entries
            .iter()
            .filter(|entry| entry.kind == Kind::Unsupported)
            .count();
        let mut text = String::new();
        text.push_str(&format!("Directory measured: {}\n", self.root.display()));
        text.push_str(&format!(
            "Bounds applied: depth {} · at most {} entries · at most {} bytes · at most {} s\n",
            self.bounds.max_depth,
            self.bounds.max_entries,
            self.bounds.max_bytes,
            self.bounds.max_duration.as_secs()
        ));
        text.push_str(&format!(
            "Observed: {files} file(s), {directories} director(y/ies), {links} link(s),              {unsupported} other entr(y/ies), {} byte(s) in files.\n",
            self.entries
                .iter()
                .filter(|entry| entry.kind == Kind::File)
                .map(|entry| entry.bytes)
                .sum::<u64>()
        ));
        text.push_str(&format!(
            "Coverage: {}.\n",
            if self.complete && self.denied > 0 {
                // `complete` still means "the walk was not cut short"; the sentence must not claim
                // that a protected folder was described when it was deliberately not listed.
                "every entry inside the bounds that the policy allows was described"
            } else if self.complete {
                "every entry inside the bounds was described"
            } else {
                "PARTIAL — the walk stopped before the tree was exhausted"
            }
        ));
        if let Some(stopped) = self.stopped {
            text.push_str(&format!(
                "Walk stopped because: {}.\n",
                match stopped {
                    Stopped::Cancelled => "the owner cancelled it",
                    Stopped::Limit => "a bound was reached",
                }
            ));
        }
        if self.denied > 0 {
            // Counted, never named, and said out loud: a measurement that silently omitted a
            // protected folder would read as a tree that does not contain it.
            text.push_str(&format!(
                "Not listed: {} path(s) the security policy denies. Their names are not reported.\n",
                self.denied
            ));
        }
        let summary = self.exclusion_summary();
        if !summary.is_empty() {
            text.push_str("Entries not contributing, by reason:\n");
            for (key, count) in summary {
                text.push_str(&format!("- {key}: {count}\n"));
            }
        }
        if !self.unreadable_directories.is_empty() {
            text.push_str("Directories that could not be listed:\n");
            for (path, reason) in &self.unreadable_directories {
                text.push_str(&format!("- {}: {reason}\n", path.display()));
            }
        }
        text.push_str("\nEntries, in the order they were described:\n");
        for entry in &self.entries {
            let marker = match &entry.excluded {
                None => String::new(),
                Some(excluded) => format!(" [{}]", excluded.name()),
            };
            let size = if entry.kind == Kind::File {
                format!(" {} bytes", entry.bytes)
            } else {
                String::new()
            };
            text.push_str(&format!(
                "- {}{}{} ({}){}",
                entry.relative.display(),
                size,
                if entry.kind == Kind::Directory {
                    "/"
                } else {
                    ""
                },
                match entry.kind {
                    Kind::File => "file",
                    Kind::Directory => "directory",
                    Kind::Link => "link, not followed",
                    Kind::Unsupported => "not a regular file",
                },
                marker
            ));
            text.push('\n');
        }
        text
    }

    /// Absolute path of an entry, refusing one that would leave the root.
    pub fn absolute(&self, entry: &Entry) -> Option<PathBuf> {
        let candidate = self.root.join(&entry.relative);
        contained(&self.resolved_root, &candidate).then_some(candidate)
    }
}

/// Walk `root` within `bounds`, reporting progress and honouring cancellation.
///
/// The walk is breadth-first over directories in a fixed order and within each directory
/// in name order (case-insensitively, then by exact bytes for a stable tie-break), so two
/// runs over an unchanged tree describe the same list.
pub fn inventory(
    root: &Path,
    bounds: Bounds,
    filters: Filters,
    denied: &crate::policy::DenySet,
    cancelled: &dyn Fn() -> bool,
    progress: &mut dyn FnMut(&Progress),
) -> Result<Inventory, String> {
    bounds.validate()?;
    if !root.is_absolute() || root.components().any(|part| part == Component::ParentDir) {
        return Err("inventory.root.absolute".into());
    }
    let resolved_root = std::fs::canonicalize(root)
        .map_err(|error| format!("inventory.root.unreadable: {error}"))?;
    let metadata = std::fs::metadata(&resolved_root)
        .map_err(|error| format!("inventory.root.unreadable: {error}"))?;
    if !metadata.is_dir() {
        return Err("inventory.root.not_directory".into());
    }

    let started = Instant::now();
    let mut inventory = Inventory {
        root: root.to_path_buf(),
        resolved_root: resolved_root.clone(),
        entries: Vec::new(),
        denied: 0,
        stopped: None,
        complete: true,
        bounds: bounds.clone(),
        filters: filters.clone(),
        unreadable_directories: Vec::new(),
    };
    let mut counters = Progress::default();
    // The queue holds directories still to list, so a limit stops the walk at a directory
    // boundary rather than in the middle of one.
    let mut queue: Vec<(PathBuf, usize)> = vec![(PathBuf::new(), 0)];

    while let Some((relative, depth)) = queue.pop() {
        if cancelled() {
            inventory.stopped = Some(Stopped::Cancelled);
            inventory.complete = false;
            break;
        }
        if started.elapsed() > bounds.max_duration {
            inventory.stopped = Some(Stopped::Limit);
            inventory.complete = false;
            break;
        }
        let directory = root.join(&relative);
        let listing = match std::fs::read_dir(&directory) {
            Ok(listing) => listing,
            Err(error) => {
                inventory
                    .unreadable_directories
                    .push((relative.clone(), error.to_string()));
                inventory.complete = false;
                continue;
            }
        };
        let mut children: Vec<_> = listing.filter_map(Result::ok).collect();
        children.sort_by(|left, right| stable_order(&left.file_name(), &right.file_name()));
        counters.current = relative.clone();
        let mut subdirectories: Vec<PathBuf> = Vec::new();
        for child in children {
            if inventory.entries.len() >= bounds.max_entries {
                inventory.entries.push(Entry {
                    relative: relative.join(child.file_name()),
                    depth: depth + 1,
                    kind: Kind::Unsupported,
                    bytes: 0,
                    excluded: Some(Excluded::CountLimit),
                });
                inventory.stopped = Some(Stopped::Limit);
                inventory.complete = false;
                break;
            }
            let name = child.file_name();
            let child_relative = relative.join(&name);
            // A denied path is not described, not counted as visited, and not descended into. The
            // absolute spelling is canonical: the root was canonicalised and no link is followed.
            if denied.denies(&resolved_root.join(&child_relative)) {
                inventory.denied += 1;
                continue;
            }
            counters.visited += 1;
            let entry = describe(&child, &child_relative, depth + 1, &filters, &mut counters);
            let descend = entry.kind == Kind::Directory && entry.excluded.is_none();
            let over_bytes = counters.bytes > bounds.max_bytes;
            let entry = if over_bytes && entry.excluded.is_none() {
                Entry {
                    excluded: Some(Excluded::ByteLimit),
                    ..entry
                }
            } else {
                entry
            };
            if entry.excluded == Some(Excluded::ByteLimit) {
                inventory.stopped = Some(Stopped::Limit);
                inventory.complete = false;
            }
            // A directory at the depth frontier is described but not expanded, and the
            // report says so rather than implying the tree ends here.
            let entry = if entry.kind == Kind::Directory
                && entry.excluded.is_none()
                && depth + 1 >= bounds.max_depth
            {
                inventory.complete = false;
                Entry {
                    excluded: Some(Excluded::TooDeep),
                    ..entry
                }
            } else {
                entry
            };
            if descend && depth + 1 < bounds.max_depth && !over_bytes {
                subdirectories.push(child_relative.clone());
            }
            inventory.entries.push(entry);
            if inventory.stopped.is_some() {
                break;
            }
        }
        progress(&counters);
        if inventory.stopped.is_some() {
            break;
        }
        // Pushing in reverse keeps the declared name order once the stack is popped.
        for path in subdirectories.into_iter().rev() {
            queue.push((path, depth + 1));
        }
    }

    inventory.entries.sort_by(|left, right| {
        left.relative
            .components()
            .map(|part| part.as_os_str().to_os_string())
            .cmp(
                right
                    .relative
                    .components()
                    .map(|part| part.as_os_str().to_os_string()),
            )
    });
    Ok(inventory)
}

fn describe(
    child: &std::fs::DirEntry,
    relative: &Path,
    depth: usize,
    filters: &Filters,
    counters: &mut Progress,
) -> Entry {
    let name = child.file_name();
    let name_text = name.to_string_lossy();
    // `symlink_metadata` does not follow, so a link to a directory is a link here and is
    // never descended into.
    let metadata = match child.metadata() {
        Ok(metadata) => std::fs::symlink_metadata(child.path()).unwrap_or(metadata),
        Err(error) => {
            return Entry {
                relative: relative.to_path_buf(),
                depth,
                kind: Kind::Unsupported,
                bytes: 0,
                excluded: Some(Excluded::Inaccessible(error.to_string())),
            };
        }
    };
    if metadata.file_type().is_symlink() {
        return Entry {
            relative: relative.to_path_buf(),
            depth,
            kind: Kind::Link,
            bytes: 0,
            excluded: Some(Excluded::NotFollowed),
        };
    }
    if metadata.is_dir() {
        let excluded = filters
            .exclusion_for(&name_text)
            .map(|_| Excluded::Excluded("exclusion"));
        return Entry {
            relative: relative.to_path_buf(),
            depth,
            kind: Kind::Directory,
            bytes: 0,
            excluded,
        };
    }
    if !metadata.is_file() {
        return Entry {
            relative: relative.to_path_buf(),
            depth,
            kind: Kind::Unsupported,
            bytes: 0,
            excluded: None,
        };
    }
    let bytes = metadata.len();
    counters.files += 1;
    counters.bytes += bytes;
    let excluded = filters
        .exclusion_for(&name_text)
        .map(|_| Excluded::Excluded("exclusion"));
    let excluded = excluded.or_else(|| {
        (!filters.accepts_extension(relative)).then_some(Excluded::Excluded("extension"))
    });
    Entry {
        relative: relative.to_path_buf(),
        depth,
        kind: Kind::File,
        bytes,
        excluded,
    }
}

/// True when `candidate`, resolved as far as it exists, is inside `root`.
fn contained(root: &Path, candidate: &Path) -> bool {
    let Ok(relative) = candidate.strip_prefix(root) else {
        // The caller passed an unresolved path: resolve the parent chain instead.
        let Some(parent) = candidate.parent() else {
            return false;
        };
        return std::fs::canonicalize(parent)
            .map(|parent| parent.starts_with(root))
            .unwrap_or(false);
    };
    !relative
        .components()
        .any(|part| part == Component::ParentDir)
}

/// Total order over names that does not depend on the platform's byte collation.
fn stable_order(left: &std::ffi::OsStr, right: &std::ffi::OsStr) -> std::cmp::Ordering {
    let left_text = left.to_string_lossy();
    let right_text = right.to_string_lossy();
    left_text
        .to_lowercase()
        .cmp(&right_text.to_lowercase())
        .then_with(|| left_text.cmp(&right_text))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::policy::DenySet;
    use std::fs;

    fn tree() -> tempfile::TempDir {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir_all(root.path().join("src/nested")).unwrap();
        fs::create_dir_all(root.path().join("docs")).unwrap();
        fs::write(root.path().join("README.md"), b"root readme").unwrap();
        fs::write(root.path().join("src/main.rs"), b"fn main() {}").unwrap();
        fs::write(root.path().join("src/lib.rs"), b"pub fn a() {}").unwrap();
        fs::write(root.path().join("src/nested/deep.rs"), b"deep").unwrap();
        fs::write(root.path().join("docs/guide.md"), b"guide").unwrap();
        fs::write(root.path().join("big.log"), vec![b'x'; 4096]).unwrap();
        root
    }

    fn run(root: &Path, bounds: Bounds, filters: Filters) -> Inventory {
        inventory(
            root,
            bounds,
            filters,
            &DenySet::default(),
            &|| false,
            &mut |_| {},
        )
        .unwrap()
    }

    /// The same walk, with a policy's deny list.
    fn walk_denying(root: &Path, denied: &DenySet) -> Inventory {
        inventory(
            root,
            Bounds::default(),
            Filters::default(),
            denied,
            &|| false,
            &mut |_| {},
        )
        .unwrap()
    }

    #[test]
    fn a_denied_folder_is_not_measured_and_its_name_is_not_reported() {
        // The measurement is what a model reads: a denied folder that appeared as an entry, even as
        // an excluded one, would hand over the name the deny list exists to withhold.
        let root = tree();
        fs::create_dir_all(root.path().join("secrets")).unwrap();
        fs::write(root.path().join("secrets/key.pem"), b"PRIVATE").unwrap();
        fs::write(root.path().join("secrets/notes.txt"), b"private notes").unwrap();
        fs::write(root.path().join("credentials.env"), b"TOKEN=1").unwrap();
        let denied = DenySet::resolved([
            root.path().join("secrets"),
            root.path().join("credentials.env"),
        ]);

        let measured = walk_denying(root.path(), &denied);
        assert_eq!(measured.denied, 2, "the folder and the file, each once");
        assert!(
            !measured
                .entries
                .iter()
                .any(|entry| entry.relative.starts_with("secrets")),
            "the denied folder is not described at all: {:?}",
            measured
                .entries
                .iter()
                .map(|entry| entry.relative.clone())
                .collect::<Vec<_>>()
        );
        assert!(
            !measured
                .entries
                .iter()
                .any(|entry| entry.relative == Path::new("credentials.env"))
        );
        // Nothing was read out of the folder, and the count is visible in the report.
        assert_eq!(measured.candidates().count(), 6, "the six allowed files");
        let report = measured.report();
        assert!(report.contains("Not listed: 2 path(s)"), "{report}");
        assert!(
            report.contains("that the policy allows"),
            "the coverage line must not claim the denied folder was described: {report}"
        );
        assert!(!report.contains("secrets"), "{report}");
        assert!(!report.contains("credentials"), "{report}");
        assert!(measured.complete, "a denial is not an incomplete walk");

        // Without the deny list the same tree measures them, so the set is what changed the answer.
        let open = walk_denying(root.path(), &DenySet::default());
        assert_eq!(open.denied, 0);
        assert!(
            open.entries
                .iter()
                .any(|entry| entry.relative == Path::new("credentials.env"))
        );
        assert!(open.candidates().count() > measured.candidates().count());
    }

    #[test]
    fn an_inventory_describes_kinds_sizes_and_depth() {
        let root = tree();
        let inventory = run(root.path(), Bounds::default(), Filters::default());
        assert!(inventory.complete);
        assert!(inventory.stopped.is_none());
        let readme = inventory
            .entries
            .iter()
            .find(|entry| entry.relative == Path::new("README.md"))
            .unwrap();
        assert_eq!(readme.kind, Kind::File);
        assert_eq!(readme.depth, 1);
        assert_eq!(readme.bytes, 11);
        assert!(readme.is_readable_file());
        let src = inventory
            .entries
            .iter()
            .find(|entry| entry.relative == Path::new("src"))
            .unwrap();
        assert_eq!(src.kind, Kind::Directory);
        let deep = inventory
            .entries
            .iter()
            .find(|entry| entry.relative == Path::new("src/nested/deep.rs"))
            .unwrap();
        assert_eq!(deep.depth, 3);
        assert_eq!(inventory.candidates().count(), 6);
        assert_eq!(inventory.candidate_bytes(), 11 + 12 + 13 + 4 + 5 + 4096);
    }

    #[test]
    fn the_same_tree_produces_the_same_order_every_time() {
        let root = tree();
        let first = run(root.path(), Bounds::default(), Filters::default());
        let second = run(root.path(), Bounds::default(), Filters::default());
        let names: Vec<_> = first
            .entries
            .iter()
            .map(|entry| entry.relative.clone())
            .collect();
        let again: Vec<_> = second
            .entries
            .iter()
            .map(|entry| entry.relative.clone())
            .collect();
        assert_eq!(names, again);
        // And the order is the documented one: parents before children, names sorted.
        let src_index = names
            .iter()
            .position(|path| path == Path::new("src"))
            .unwrap();
        let main_index = names
            .iter()
            .position(|path| path == Path::new("src/main.rs"))
            .unwrap();
        assert!(src_index < main_index);
    }

    #[test]
    fn a_depth_bound_reports_what_it_did_not_describe() {
        let root = tree();
        let inventory = run(
            root.path(),
            Bounds {
                max_depth: 1,
                ..Bounds::default()
            },
            Filters::default(),
        );
        assert!(!inventory.complete, "a bounded walk is not a full review");
        // A directory at the frontier is described, and marked as not expanded.
        let src = inventory
            .entries
            .iter()
            .find(|entry| entry.relative == Path::new("src"))
            .expect("the frontier directory is reported");
        assert_eq!(src.kind, Kind::Directory);
        assert_eq!(src.excluded, Some(Excluded::TooDeep));
        // Its contents were never observed, and are not invented.
        assert!(
            !inventory
                .entries
                .iter()
                .any(|entry| entry.relative == Path::new("src/main.rs"))
        );
        // The direct files are still measured.
        assert!(
            inventory
                .candidates()
                .any(|entry| entry.relative == Path::new("README.md"))
        );
    }

    #[test]
    fn a_deeper_bound_describes_more_and_still_reports_the_frontier() {
        let root = tree();
        let inventory = run(
            root.path(),
            Bounds {
                max_depth: 2,
                ..Bounds::default()
            },
            Filters::default(),
        );
        assert!(!inventory.complete);
        assert!(
            inventory
                .candidates()
                .any(|entry| entry.relative == Path::new("src/main.rs"))
        );
        let nested = inventory
            .entries
            .iter()
            .find(|entry| entry.relative == Path::new("src/nested"))
            .unwrap();
        assert_eq!(nested.excluded, Some(Excluded::TooDeep));
        assert!(
            !inventory
                .entries
                .iter()
                .any(|entry| entry.relative == Path::new("src/nested/deep.rs"))
        );
        // No entry is described twice.
        let mut names: Vec<_> = inventory
            .entries
            .iter()
            .map(|entry| entry.relative.clone())
            .collect();
        let count = names.len();
        names.dedup();
        assert_eq!(names.len(), count, "the report must not repeat an entry");
    }

    #[test]
    fn an_entry_count_bound_stops_the_walk_and_says_so() {
        let root = tree();
        let inventory = run(
            root.path(),
            Bounds {
                max_entries: 3,
                ..Bounds::default()
            },
            Filters::default(),
        );
        assert!(!inventory.complete);
        assert_eq!(inventory.stopped, Some(Stopped::Limit));
        assert!(inventory.entries.len() <= 4);
        assert!(
            inventory
                .entries
                .iter()
                .any(|entry| entry.excluded == Some(Excluded::CountLimit))
        );
    }

    #[test]
    fn a_byte_bound_stops_the_walk_and_says_so() {
        let root = tree();
        let inventory = run(
            root.path(),
            Bounds {
                max_bytes: 20,
                ..Bounds::default()
            },
            Filters::default(),
        );
        assert!(!inventory.complete);
        assert!(
            inventory
                .entries
                .iter()
                .any(|entry| entry.excluded == Some(Excluded::ByteLimit))
        );
    }

    #[test]
    fn cancellation_is_reported_rather_than_hidden() {
        let root = tree();
        let inventory = inventory(
            root.path(),
            Bounds::default(),
            Filters::default(),
            &DenySet::default(),
            &|| true,
            &mut |_| {},
        )
        .unwrap();
        assert_eq!(inventory.stopped, Some(Stopped::Cancelled));
        assert!(!inventory.complete);
        assert!(inventory.entries.is_empty());
    }

    #[test]
    fn progress_is_reported_before_the_walk_finishes() {
        let root = tree();
        let mut seen = Vec::new();
        inventory(
            root.path(),
            Bounds::default(),
            Filters::default(),
            &DenySet::default(),
            &|| false,
            &mut |progress| seen.push(progress.clone()),
        )
        .unwrap();
        assert!(!seen.is_empty(), "the caller must be able to show progress");
        assert!(seen.iter().any(|progress| progress.files > 0));
    }

    #[test]
    fn an_extension_filter_marks_the_rest_without_hiding_it() {
        let root = tree();
        let inventory = run(
            root.path(),
            Bounds::default(),
            Filters {
                extensions: vec!["rs".into()],
                exclusions: Vec::new(),
            },
        );
        assert!(inventory.complete, "filtering is not truncating");
        assert_eq!(inventory.candidates().count(), 3);
        let readme = inventory
            .entries
            .iter()
            .find(|entry| entry.relative == Path::new("README.md"))
            .unwrap();
        assert_eq!(readme.kind, Kind::File);
        assert_eq!(readme.excluded, Some(Excluded::Excluded("extension")));
    }

    #[test]
    fn an_excluded_directory_is_reported_and_not_descended_into() {
        let root = tree();
        let inventory = run(
            root.path(),
            Bounds::default(),
            Filters {
                extensions: Vec::new(),
                exclusions: vec!["nested".into(), "*.log".into()],
            },
        );
        let nested = inventory
            .entries
            .iter()
            .find(|entry| entry.relative == Path::new("src/nested"))
            .unwrap();
        assert_eq!(nested.excluded, Some(Excluded::Excluded("exclusion")));
        assert!(
            !inventory
                .entries
                .iter()
                .any(|entry| entry.relative == Path::new("src/nested/deep.rs"))
        );
        let log = inventory
            .entries
            .iter()
            .find(|entry| entry.relative == Path::new("big.log"))
            .unwrap();
        assert_eq!(log.excluded, Some(Excluded::Excluded("exclusion")));
    }

    #[cfg(unix)]
    #[test]
    fn a_link_is_recorded_and_never_followed_out_of_the_root() {
        let root = tree();
        let outside = tempfile::tempdir().unwrap();
        fs::write(outside.path().join("secret.txt"), b"private").unwrap();
        std::os::unix::fs::symlink(outside.path(), root.path().join("escape")).unwrap();
        let inventory = run(root.path(), Bounds::default(), Filters::default());
        let link = inventory
            .entries
            .iter()
            .find(|entry| entry.relative == Path::new("escape"))
            .unwrap();
        assert_eq!(link.kind, Kind::Link);
        assert_eq!(link.excluded, Some(Excluded::NotFollowed));
        assert!(
            !inventory
                .candidates()
                .any(|entry| entry.relative.starts_with("escape"))
        );
        // Nothing outside the root appears anywhere in the report.
        assert!(
            !inventory
                .entries
                .iter()
                .any(|entry| entry.relative.to_string_lossy().contains("secret"))
        );
    }

    #[test]
    fn a_root_that_is_not_a_directory_or_not_absolute_is_refused() {
        let root = tree();
        let file = root.path().join("README.md");
        assert!(
            inventory(
                &file,
                Bounds::default(),
                Filters::default(),
                &DenySet::default(),
                &|| false,
                &mut |_| {}
            )
            .is_err()
        );
        assert!(
            inventory(
                Path::new("relative"),
                Bounds::default(),
                Filters::default(),
                &DenySet::default(),
                &|| false,
                &mut |_| {}
            )
            .is_err()
        );
        assert!(
            inventory(
                &root.path().join("..").join("elsewhere"),
                Bounds::default(),
                Filters::default(),
                &DenySet::default(),
                &|| false,
                &mut |_| {}
            )
            .is_err()
        );
    }

    #[test]
    fn bounds_must_be_positive() {
        for bounds in [
            Bounds {
                max_depth: 0,
                ..Bounds::default()
            },
            Bounds {
                max_entries: 0,
                ..Bounds::default()
            },
            Bounds {
                max_bytes: 0,
                ..Bounds::default()
            },
            Bounds {
                max_duration: Duration::ZERO,
                ..Bounds::default()
            },
        ] {
            assert!(bounds.validate().is_err());
        }
        assert!(Bounds::default().validate().is_ok());
    }

    #[test]
    fn the_report_states_facts_and_what_was_not_looked_at() {
        let root = tree();
        let inventory = run(root.path(), Bounds::default(), Filters::default());
        let report = inventory.report();
        assert!(report.contains("Bounds applied: depth 3"));
        assert!(report.contains("every entry inside the bounds was described"));
        assert!(report.contains("README.md 11 bytes"));
        let nested = format!(
            "src{}nested{}",
            std::path::MAIN_SEPARATOR,
            std::path::MAIN_SEPARATOR
        );
        assert!(
            report.contains(&nested),
            "report should name {nested}: {report}"
        );
        assert!(report.contains("(directory)"));

        let bounded = run(
            root.path(),
            Bounds {
                max_depth: 1,
                ..Bounds::default()
            },
            Filters {
                extensions: Vec::new(),
                exclusions: vec!["docs".into()],
            },
        );
        let report = bounded.report();
        assert!(report.contains("PARTIAL"));
        assert!(
            report.contains("[depth]"),
            "the frontier is named: {report}"
        );
        assert!(
            report.contains("[exclusion]"),
            "the exclusion is named: {report}"
        );
        assert!(
            !report.contains("main.rs"),
            "unread content is not invented"
        );
    }

    #[test]
    fn an_absolute_path_outside_the_root_is_never_offered() {
        let root = tree();
        let inventory = run(root.path(), Bounds::default(), Filters::default());
        let readme = inventory
            .entries
            .iter()
            .find(|entry| entry.relative == Path::new("README.md"))
            .unwrap();
        assert_eq!(
            inventory.absolute(readme).unwrap(),
            root.path().join("README.md")
        );
        let escape = Entry {
            relative: PathBuf::from("../escape.md"),
            depth: 1,
            kind: Kind::File,
            bytes: 0,
            excluded: None,
        };
        assert!(inventory.absolute(&escape).is_none());
    }
}
