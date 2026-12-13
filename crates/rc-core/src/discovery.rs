//! Finding files by name, deterministically and without a provider (Phase 42.3).
//!
//! "Intelligent" search in this project means *sensible behaviour*: a predictable walk, a predictable
//! order, sensible ranking, and results that arrive while the owner keeps working. It does **not** mean a
//! language model, and nothing here may ever require one — an ordinary user's search stays local, free and
//! fast.
//!
//! The engine is deliberately a plain walk with three properties that matter more than cleverness:
//!
//! * **Bounded.** A result ceiling, a batch ceiling and an exclusion list: a search of a huge tree returns
//!   promptly, tells the caller it was truncated, and cannot be made to allocate without limit.
//! * **Cancellable.** The same [`CancelToken`] the copy engine uses; cancellation is observed between
//!   entries, so a slow volume stops quickly.
//! * **Streaming.** Results are handed over in batches, so a surface can show them as they arrive without
//!   one message per file and without blocking the caller's frame.
//!
//! What it is not: an index. Nothing is persisted, nothing runs in the background, and a search costs
//! exactly the traversal it performs — which is why there is no startup cost when nobody searches.
//!
//! Identity is the path. A result list that is re-sorted or appended to must not lose track of which row a
//! person accepted, so [`Found::id`] is stable and comparison uses it rather than a position.

use crate::ops::CancelToken;
use std::path::{Path, PathBuf};

/// How a name is compared with the query.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaseMode {
    /// Byte-identical, which is what a case-sensitive file system means by a name.
    Sensitive,
    /// Ignoring case, for discovery where the owner is looking for a file and not for a spelling.
    Insensitive,
}

/// What the query asks of a name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NameQuery {
    /// The whole name, without the directory.
    Exact(String),
    /// Any part of the name, which is what a person typing three letters means.
    Partial(String),
}

impl NameQuery {
    /// The text being looked for.
    pub fn text(&self) -> &str {
        match self {
            NameQuery::Exact(text) | NameQuery::Partial(text) => text,
        }
    }

    /// True when this name answers the query.
    pub fn matches(&self, name: &str, case: CaseMode) -> bool {
        let (needle, haystack) = match case {
            CaseMode::Sensitive => (self.text().to_string(), name.to_string()),
            CaseMode::Insensitive => (self.text().to_lowercase(), name.to_lowercase()),
        };
        match self {
            NameQuery::Exact(_) => haystack == needle,
            // An empty needle asks for every name, which is what a bare `*` mask means.
            NameQuery::Partial(_) => haystack.contains(&needle),
        }
    }

    /// How well this name answers the query: 0 exact, 1 prefix, 2 elsewhere, 3 not at all.
    ///
    /// A tier rather than a score, because a score invites tuning and a tier is a statement a person can
    /// check: an exact name outranks a prefix, which outranks a match in the middle. Ties fall back to the
    /// path's depth and then its text, so the order is fully determined.
    pub fn tier(&self, name: &str, case: CaseMode) -> u8 {
        if !self.matches(name, case) {
            return 3;
        }
        let (needle, haystack) = match case {
            CaseMode::Sensitive => (self.text().to_string(), name.to_string()),
            CaseMode::Insensitive => (self.text().to_lowercase(), name.to_lowercase()),
        };
        match self {
            NameQuery::Exact(_) => 0,
            NameQuery::Partial(_) if haystack.starts_with(&needle) => 1,
            NameQuery::Partial(_) => 2,
        }
    }
}

/// One search.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Query {
    /// Where to start. Nothing outside it is ever visited, which is the scope rule.
    pub root: PathBuf,
    pub name: NameQuery,
    pub case: CaseMode,
    /// Lower-case extensions without the dot; empty means "any".
    pub extensions: Vec<String>,
    pub include_hidden: bool,
    /// Descend into subdirectories.
    pub recurse: bool,
    /// Stop after this many results.
    pub max_results: usize,
    /// Directories never entered, matched by prefix.
    pub exclusions: Vec<PathBuf>,
}

/// The batch ceiling: results are handed over in chunks of at most this many.
///
/// A per-file callback would mean one wake-up per entry in a tree of thousands; one callback for the whole
/// search would mean the surface showing nothing until the end. A batch is the compromise, and it is a
/// constant so the cost per wake-up is bounded.
pub const BATCH: usize = 64;

impl Query {
    /// A query for one exact name under `root`.
    pub fn exact(root: impl Into<PathBuf>, name: impl Into<String>) -> Self {
        Query {
            root: root.into(),
            name: NameQuery::Exact(name.into()),
            case: CaseMode::Insensitive,
            extensions: Vec::new(),
            include_hidden: false,
            recurse: true,
            max_results: 5_000,
            exclusions: Vec::new(),
        }
    }

    /// A query for part of a name under `root`.
    pub fn partial(root: impl Into<PathBuf>, text: impl Into<String>) -> Self {
        Query {
            name: NameQuery::Partial(text.into()),
            case: CaseMode::Insensitive,
            ..Query::exact(root, "")
        }
    }

    /// Restrict to these extensions.
    pub fn with_extensions(
        mut self,
        extensions: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self {
        self.extensions = extensions
            .into_iter()
            .map(|extension| extension.into().trim_start_matches('.').to_lowercase())
            .filter(|extension| !extension.is_empty())
            .collect();
        self
    }

    /// Compare names byte-identically.
    pub fn case_sensitive(mut self) -> Self {
        self.case = CaseMode::Sensitive;
        self
    }

    /// Stop after this many results.
    pub fn limited_to(mut self, max_results: usize) -> Self {
        self.max_results = max_results;
        self
    }

    /// Never enter these directories.
    pub fn excluding(mut self, exclusions: impl IntoIterator<Item = PathBuf>) -> Self {
        self.exclusions = exclusions.into_iter().collect();
        self
    }

    /// True when this directory must not be entered.
    fn excluded(&self, directory: &Path) -> bool {
        self.exclusions
            .iter()
            .any(|excluded| directory.starts_with(excluded))
    }

    /// True when this file's extension is wanted.
    fn extension_wanted(&self, name: &str) -> bool {
        if self.extensions.is_empty() {
            return true;
        }
        let extension = Path::new(name)
            .extension()
            .map(|extension| extension.to_string_lossy().to_lowercase());
        extension.is_some_and(|extension| self.extensions.contains(&extension))
    }
}

/// One thing found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    pub path: PathBuf,
    /// The entry's own name, which is what a listing searches.
    pub name: String,
    pub is_dir: bool,
    /// Size in bytes; zero for a directory, which has none.
    pub size: u64,
}

impl Found {
    /// A stable identity for this result.
    ///
    /// The path, not the position: a list that appends or reorders between frames must not change which row
    /// a person is pointing at, and re-accepting the same row must reveal the same file.
    pub fn id(&self) -> String {
        self.path.to_string_lossy().into_owned()
    }

    /// How well this result answers the query, for ordering.
    pub fn tier(&self, query: &Query) -> u8 {
        query.name.tier(&self.name, query.case)
    }

    /// The total order a result list uses: tier, then shallower path, then name, then path.
    ///
    /// Fully determined, so the same tree gives the same order on every run and a re-sort cannot reshuffle
    /// two equal results into each other's places.
    pub fn order_key(&self, query: &Query) -> (u8, usize, String, String) {
        (
            self.tier(query),
            self.path.components().count(),
            self.name.to_lowercase(),
            self.id(),
        )
    }
}

/// What one walk found, and whether it was cut short.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Report {
    /// Results handed to the caller.
    pub matched: usize,
    /// Directory entries examined.
    pub scanned: u64,
    /// True when `max_results` stopped the walk.
    pub truncated: bool,
    /// True when the caller cancelled.
    pub cancelled: bool,
    /// Directories that could not be read.
    pub unreadable: usize,
}

/// Walk `query`, handing results over in batches.
///
/// The order is depth-first with entries sorted by name, so a given tree produces the same results in the
/// same order every time — the property that makes a "stable highlighted result" possible while results
/// stream in. Cancellation and the result ceiling are both observed between entries.
pub fn walk(query: &Query, cancel: &CancelToken, on_batch: &mut dyn FnMut(Vec<Found>)) -> Report {
    let mut report = Report::default();
    let mut batch: Vec<Found> = Vec::with_capacity(BATCH);
    let mut stack: Vec<PathBuf> = vec![query.root.clone()];
    while let Some(directory) = stack.pop() {
        if cancel.is_cancelled() {
            report.cancelled = true;
            break;
        }
        if query.excluded(&directory) {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(&directory) else {
            // An unreadable directory is counted and left behind: one permission problem in a tree must not
            // end the search.
            report.unreadable += 1;
            continue;
        };
        let mut children: Vec<PathBuf> = Vec::new();
        for entry in entries.flatten() {
            if cancel.is_cancelled() {
                report.cancelled = true;
                break;
            }
            report.scanned += 1;
            let name = entry.file_name().to_string_lossy().into_owned();
            if !query.include_hidden && name.starts_with('.') {
                continue;
            }
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                if query.recurse {
                    children.push(entry.path());
                }
                continue;
            }
            if !kind.is_file() {
                // Links, sockets and devices are not what a name search is looking for.
                continue;
            }
            if !query.name.matches(&name, query.case) || !query.extension_wanted(&name) {
                continue;
            }
            if report.matched >= query.max_results {
                report.truncated = true;
                break;
            }
            report.matched += 1;
            batch.push(Found {
                path: entry.path(),
                name,
                is_dir: false,
                size: entry.metadata().map(|meta| meta.len()).unwrap_or(0),
            });
            if batch.len() >= BATCH {
                on_batch(std::mem::replace(&mut batch, Vec::with_capacity(BATCH)));
            }
        }
        if report.truncated || report.cancelled {
            break;
        }
        children.sort();
        // Depth-first in name order: the first subdirectory is visited first, which is what makes the
        // streaming order readable rather than random.
        while let Some(child) = children.pop() {
            stack.push(child);
        }
    }
    if !batch.is_empty() {
        on_batch(batch);
    }
    report
}

/// Order a result list by the query's own ranking, keeping identity stable.
///
/// Sorting a `Vec` that a surface holds keeps the currently highlighted row highlighted by id rather than
/// by index, which is why identity is the path and not the position.
pub fn order(results: &mut [Found], query: &Query) {
    results.sort_by_key(|found| found.order_key(query));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree() -> tempfile::TempDir {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("README.md"), "readme").unwrap();
        std::fs::write(root.path().join("readme.txt"), "text").unwrap();
        std::fs::write(root.path().join("notes.log"), "log").unwrap();
        std::fs::write(root.path().join(".hidden.txt"), "hidden").unwrap();
        std::fs::create_dir_all(root.path().join("deep/inner")).unwrap();
        std::fs::write(root.path().join("deep/inner/README.md"), "nested").unwrap();
        std::fs::write(root.path().join("deep/other.rs"), "code").unwrap();
        root
    }

    fn collect(query: &Query) -> (Vec<Found>, Report) {
        let mut found = Vec::new();
        let report = walk(query, &CancelToken::new(), &mut |batch| found.extend(batch));
        (found, report)
    }

    #[test]
    fn an_exact_name_finds_every_spelling_case_and_reports_how_much_it_looked_at() {
        let root = tree();
        let (found, report) = collect(&Query::exact(root.path(), "README.md"));
        // Case-insensitive by default, and *exact* still means the whole name: both `README.md` spellings
        // answer it, while `readme.txt` is a different name and does not.
        assert_eq!(found.len(), 2, "the root one and the nested one");
        assert!(
            found
                .iter()
                .all(|item| item.name.eq_ignore_ascii_case("README.md"))
        );
        assert_eq!(report.matched, found.len());
        assert!(report.scanned >= 6, "the walk counted what it examined");
        assert!(!report.truncated && !report.cancelled);

        // The same query case-sensitively finds only the exact spelling.
        let (found, _) = collect(&Query::exact(root.path(), "README.md").case_sensitive());
        assert!(found.iter().all(|item| item.name == "README.md"));
        assert_eq!(found.len(), 2, "the root one and the nested one");
    }

    #[test]
    fn a_partial_name_matches_anywhere_and_ranks_a_prefix_first() {
        let root = tree();
        let (found, _) = collect(&Query::partial(root.path(), "read"));
        assert!(
            found
                .iter()
                .all(|item| item.name.to_lowercase().contains("read"))
        );
        // A prefix match outranks a match in the middle: the tier is the first ordering key.
        let mut ranked = found.clone();
        order(&mut ranked, &Query::partial(root.path(), "read"));
        assert_eq!(ranked[0].tier(&Query::partial(root.path(), "read")), 1);
        // Shallow before deep when the tier is equal, so the nearest answer comes first.
        let positions: Vec<usize> = ranked
            .iter()
            .map(|item| item.path.components().count())
            .collect();
        assert!(
            positions.windows(2).all(|pair| pair[0] <= pair[1]),
            "{positions:?}"
        );
    }

    #[test]
    fn an_extension_filter_narrows_the_same_walk() {
        let root = tree();
        let (found, _) = collect(&Query::partial(root.path(), "read").with_extensions(["md"]));
        assert!(found.iter().all(|item| item.name.ends_with(".md")));
        assert_eq!(found.len(), 2, "the root and the nested README");
        // A dot in the query is tolerated, because a person types one.
        let (found, _) = collect(&Query::partial(root.path(), "notes").with_extensions([".log"]));
        assert_eq!(found.len(), 1);
    }

    #[test]
    fn the_search_never_leaves_its_root_and_never_enters_an_excluded_directory() {
        let root = tree();
        let (found, _) = collect(&Query::partial(root.path(), "read"));
        assert!(
            found.iter().all(|item| item.path.starts_with(root.path())),
            "nothing outside the root"
        );
        let excluded = root.path().join("deep");
        let (found, _) =
            collect(&Query::partial(root.path(), "read").excluding([excluded.clone()]));
        assert!(
            found.iter().all(|item| !item.path.starts_with(&excluded)),
            "the excluded subtree was never visited"
        );
        assert_eq!(
            found.len(),
            2,
            "only the root matches are left (README.md and readme.txt)"
        );
    }

    #[test]
    fn hidden_entries_are_skipped_unless_asked_for() {
        let root = tree();
        let (found, _) = collect(&Query::exact(root.path(), ".hidden.txt"));
        assert!(found.is_empty(), "hidden by default");
        let mut query = Query::exact(root.path(), ".hidden.txt");
        query.include_hidden = true;
        let (found, _) = collect(&query);
        assert_eq!(found.len(), 1);
    }

    #[test]
    fn results_arrive_in_batches_so_a_surface_is_not_woken_once_per_file() {
        let root = tempfile::tempdir().unwrap();
        // More than one batch worth of matches.
        for index in 0..(BATCH + 10) {
            std::fs::write(root.path().join(format!("file-{index}.txt")), "x").unwrap();
        }
        let mut batches = 0usize;
        let mut total = 0usize;
        let report = walk(
            &Query::partial(root.path(), "file-"),
            &CancelToken::new(),
            &mut |batch| {
                batches += 1;
                assert!(batch.len() <= BATCH, "a batch is bounded");
                total += batch.len();
            },
        );
        assert_eq!(total, BATCH + 10);
        assert_eq!(report.matched, total);
        assert_eq!(batches, 2, "two batches, the second partial");
    }

    #[test]
    fn the_result_ceiling_truncates_and_says_so() {
        let root = tree();
        let (found, report) = collect(&Query::partial(root.path(), "read").limited_to(1));
        assert_eq!(found.len(), 1);
        assert!(report.truncated, "a cut-short search says it was cut short");
    }

    #[test]
    fn cancellation_stops_the_walk_and_is_reported() {
        let root = tree();
        let cancel = CancelToken::new();
        cancel.cancel();
        let mut batches = 0usize;
        let report = walk(&Query::partial(root.path(), "read"), &cancel, &mut |_| {
            batches += 1
        });
        assert!(report.cancelled);
        assert_eq!(batches, 0, "a cancelled search delivers nothing");
        assert_eq!(report.matched, 0);
    }

    #[test]
    fn identity_is_the_path_so_a_reordered_list_keeps_its_rows() {
        let root = tree();
        let (mut found, _) = collect(&Query::partial(root.path(), "read"));
        let ids_before: Vec<String> = found.iter().map(Found::id).collect();
        found.reverse();
        let ids_after: Vec<String> = found.iter().map(Found::id).collect();
        // The rows are the same rows: only the order changed, which is what lets a surface follow a
        // highlighted *item* instead of a highlighted index.
        let mut before = ids_before.clone();
        let mut after = ids_after.clone();
        before.sort();
        after.sort();
        assert_eq!(before, after);
        assert_ne!(ids_before, ids_after);
    }

    #[test]
    fn an_unreadable_directory_is_counted_and_does_not_end_the_search() {
        let root = tree();
        // A path that is a file where a directory was expected is skipped by the walk rather than failing
        // it; the fixture asks for a root that exists and is readable and then a missing root.
        let missing = root.path().join("not-there");
        let (found, report) = collect(&Query::partial(missing, "x"));
        assert!(found.is_empty());
        assert_eq!(
            report.unreadable, 1,
            "the missing root is reported as unreadable"
        );
        assert!(!report.cancelled && !report.truncated);
    }
}
