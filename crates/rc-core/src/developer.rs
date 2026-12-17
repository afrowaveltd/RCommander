//! A bounded developer toolkit over a project the owner handed over (TR.2).
//!
//! A model that is asked to work on a project needs three things the chat did not have: a way to
//! find a file, a way to read part of one, and a way to change a few lines without rewriting the
//! whole file. This module is those three, plus the rule that makes them safe to give:
//!
//! * **The scope confines, the policy authorizes.** [`ProjectScope`] is canonical roots and an
//!   identity, and nothing else — no operations, no trust, no approval. Whether a call may happen
//!   is decided by the ordinary policy and broker for every single call, exactly as it is for any
//!   other tool. Keeping the two apart is what stops a second permission engine from growing here.
//! * **Every path is resolved, not trusted.** A named path is canonicalised and checked against the
//!   roots, so `..`, an absolute path elsewhere, and a symbolic link out of the scope all fail the
//!   same way. The operations that walk a tree do not follow links at all.
//! * **An edit is anchored and exact.** A patch names the text it replaces; that text must appear
//!   exactly once, or nothing is written. The caller's revision is re-checked twice — before the
//!   backup and again at the rename — so a file somebody else changed is refused instead of
//!   overwritten.
//! * **A change is verified or it does not happen.** Writes go through [`crate::transaction`], which
//!   takes and verifies a backup first, publishes atomically, and records the manifest. Nothing
//!   here invents a second write mechanism.
//!
//! The limits are part of the contract: a search has a ceiling on files, bytes and hits, a read has
//! one on lines and bytes, and a patch has one on edits. A result says which ceiling stopped it, so
//! a reader never mistakes a truncated answer for a complete one.

use std::path::{Component, Path, PathBuf};

use crate::diff::{Diff, DiffLine, diff_lines};
use crate::policy::DenySet;
use crate::text_encoding::{decode_text, looks_like_text};
use crate::transaction::{Change, Transaction, hash_bytes};

/// How many files one `find_files` answer may carry.
pub const MAX_FIND_RESULTS: usize = 200;

/// How many content matches one `search_content` answer may carry.
pub const MAX_SEARCH_RESULTS: usize = 100;

/// How many files one content search may open.
pub const MAX_SCANNED_FILES: usize = 5_000;

/// The largest file a content search will decode.
pub const MAX_SCANNED_FILE_BYTES: u64 = 2 * 1024 * 1024;

/// How many lines one `read_lines` call may return.
pub const MAX_READ_LINES: usize = 400;

/// How many bytes one `read_lines` call may return.
pub const MAX_READ_BYTES: usize = 64 * 1024;

/// How many anchored edits one patch may contain.
pub const MAX_PATCH_EDITS: usize = 20;

/// How much of a command's output is quoted back.
pub const MAX_OUTPUT_BYTES: usize = 8 * 1024;

/// The longest a project command may run before it is stopped.
pub const MAX_COMMAND_SECONDS: u64 = 600;

/// The default deadline for one project command.
pub const DEFAULT_COMMAND_SECONDS: u64 = 120;

/// How deep a tree walk goes before it stops.
pub const MAX_DEPTH: usize = 16;

/// How much of a matched line a search result quotes.
pub const MAX_HIT_CHARS: usize = 200;

/// Why a developer operation refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DevError {
    /// The path resolves outside every root of the scope.
    Outside { path: PathBuf },
    /// The path does not exist inside the scope.
    NotFound { path: PathBuf },
    /// The file is not text, so no line or edit vocabulary applies to it.
    NotText { path: PathBuf },
    /// The file is larger than this operation will read.
    TooLarge { path: PathBuf, bytes: u64 },
    /// The file's encoding cannot be written back faithfully by this slice.
    UnsupportedEncoding { path: PathBuf, encoding: String },
    /// The content is not the revision the caller read.
    StaleRevision {
        path: PathBuf,
        expected: String,
        current: String,
    },
    /// The anchor text does not appear.
    MissingAnchor { anchor: String },
    /// The anchor text appears more than once, so replacing it would be a guess.
    AmbiguousAnchor { anchor: String, matches: usize },
    /// The edit would leave the file exactly as it is.
    NoChange,
    /// More edits than one patch may carry.
    TooManyEdits { count: usize },
    /// An argument the operation cannot use.
    Invalid(String),
    /// The filesystem refused the operation.
    Io(String),
}

impl DevError {
    /// The sentence a model or a person reads. It says what is true and, where it can, what to do.
    pub fn message(&self) -> String {
        match self {
            DevError::Outside { path } => format!(
                "“{}” is outside the folders this task may work in.",
                path.display()
            ),
            DevError::NotFound { path } => {
                format!("“{}” does not exist in this project.", path.display())
            }
            DevError::NotText { path } => format!(
                "“{}” is not a text file, so lines and anchors do not apply to it.",
                path.display()
            ),
            DevError::TooLarge { path, bytes } => format!(
                "“{}” is {bytes} bytes, more than this operation reads at once.",
                path.display()
            ),
            DevError::UnsupportedEncoding { path, encoding } => format!(
                "“{}” is stored as {encoding}, which this build will not rewrite; nothing was changed.",
                path.display()
            ),
            DevError::StaleRevision { path, .. } => format!(
                "“{}” changed since it was read. Read it again before editing it.",
                path.display()
            ),
            DevError::MissingAnchor { anchor } => format!(
                "The text to replace was not found: “{}”. Nothing was written.",
                shortened_anchor(anchor)
            ),
            DevError::AmbiguousAnchor { anchor, matches } => format!(
                "The text to replace appears {matches} times: “{}”. Include more of the surrounding \
                 lines so only one place matches.",
                shortened_anchor(anchor)
            ),
            DevError::NoChange => "The patch would leave the file exactly as it is.".to_string(),
            DevError::TooManyEdits { count } => format!(
                "{count} edits in one patch; at most {MAX_PATCH_EDITS} are applied at once. Nothing \
                 was written."
            ),
            DevError::Invalid(message) => message.clone(),
            DevError::Io(message) => message.clone(),
        }
    }
}

/// The folders and identity of one task, and nothing that could authorize anything.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectScope {
    id: String,
    roots: Vec<PathBuf>,
}

impl ProjectScope {
    /// A scope over these roots. Every root must exist; the canonical spelling is what is kept.
    pub fn new(
        id: impl Into<String>,
        roots: impl IntoIterator<Item = impl Into<PathBuf>>,
    ) -> Result<ProjectScope, DevError> {
        let mut canonical: Vec<PathBuf> = Vec::new();
        for root in roots {
            let root = root.into();
            let resolved = root.canonicalize().map_err(|error| {
                DevError::Invalid(format!("“{}” is not a folder: {error}", root.display()))
            })?;
            if !resolved.is_dir() {
                return Err(DevError::Invalid(format!(
                    "“{}” is not a folder.",
                    resolved.display()
                )));
            }
            if !canonical.contains(&resolved) {
                canonical.push(resolved);
            }
        }
        if canonical.is_empty() {
            return Err(DevError::Invalid(
                "A project scope needs at least one folder.".to_string(),
            ));
        }
        canonical.sort();
        Ok(ProjectScope {
            id: id.into(),
            roots: canonical,
        })
    }

    /// The task this scope belongs to, for the audit line and the report.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// The canonical roots, in a stable order.
    pub fn roots(&self) -> &[PathBuf] {
        &self.roots
    }

    /// The root that contains this path, when one does.
    pub fn root_of(&self, path: &Path) -> Option<&Path> {
        self.roots
            .iter()
            .find(|root| path == *root || path.starts_with(root))
            .map(PathBuf::as_path)
    }

    /// Resolve a path that must already exist, refusing anything outside the scope.
    ///
    /// A relative path is read against the scope's own roots, never against the process working
    /// directory: `src/main.rs` means the file inside the project, so a tool cannot reach a
    /// different tree by being run from somewhere else.
    pub fn resolve_existing(&self, path: impl AsRef<Path>) -> Result<PathBuf, DevError> {
        let path = path.as_ref();
        if path.is_absolute() {
            let resolved = path.canonicalize().map_err(|_| DevError::NotFound {
                path: path.to_path_buf(),
            })?;
            if self.root_of(&resolved).is_none() {
                return Err(DevError::Outside {
                    path: path.to_path_buf(),
                });
            }
            return Ok(resolved);
        }
        let mut missing = false;
        for root in &self.roots {
            let candidate = root.join(path);
            match candidate.canonicalize() {
                Ok(resolved) => {
                    if self.root_of(&resolved).is_none() {
                        // A link inside the scope that points out of it.
                        return Err(DevError::Outside {
                            path: path.to_path_buf(),
                        });
                    }
                    return Ok(resolved);
                }
                Err(_) => missing = true,
            }
        }
        if missing {
            return Err(DevError::NotFound {
                path: path.to_path_buf(),
            });
        }
        Err(DevError::Outside {
            path: path.to_path_buf(),
        })
    }

    /// Resolve a path that must not exist yet, for a guarded create.
    ///
    /// The parent must already exist inside the scope and is resolved through
    /// [`Self::resolve_existing`], so a link in the middle of the path cannot leave the roots. The
    /// last component is a single ordinary name: a parent step or a trailing separator is refused
    /// instead of interpreted. An entry already at the destination is refused, because a create
    /// must never replace what is there.
    pub fn resolve_new(&self, path: impl AsRef<Path>) -> Result<PathBuf, DevError> {
        let path = path.as_ref();
        let Some(Component::Normal(name)) = path.components().next_back() else {
            return Err(DevError::Invalid(
                "A new file needs an ordinary name, without a parent step or separator."
                    .to_string(),
            ));
        };
        let parent = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .map(|parent| self.resolve_existing(parent))
            .transpose()?
            .unwrap_or_else(|| self.roots[0].clone());
        let candidate = parent.join(name);
        if std::fs::symlink_metadata(&candidate).is_ok() {
            return Err(DevError::Invalid(format!(
                "“{}” already exists; a create does not replace it.",
                candidate.display()
            )));
        }
        Ok(candidate)
    }

    /// The portable spelling of a resolved path: relative to its root, `/`-separated.
    fn portable(&self, resolved: &Path) -> String {
        let relative = self
            .root_of(resolved)
            .and_then(|root| resolved.strip_prefix(root).ok())
            .unwrap_or(resolved);
        relative
            .components()
            .filter_map(|component| match component {
                Component::Normal(part) => Some(part.to_string_lossy().to_string()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("/")
    }
}

/// One file a search found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FoundFile {
    /// Portable spelling relative to the scope root (`src/main.rs`).
    pub path: String,
    pub bytes: u64,
}

impl FoundFile {
    /// The path a caller can read, in this platform's own spelling.
    pub fn native(&self) -> PathBuf {
        PathBuf::from(&self.path)
    }
}

/// One answer from [`find_files`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FindOutcome {
    pub files: Vec<FoundFile>,
    /// True when more files matched than the answer could carry.
    pub truncated: bool,
    /// How many entries the policy's deny list kept out of the walk.
    ///
    /// A count and never a list: the names of the denied paths are exactly what the owner chose not
    /// to share, and this answer travels to a model that may be at a hosted provider.
    pub denied: usize,
}

/// One content match.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContentHit {
    /// Portable spelling relative to the scope root.
    pub path: String,
    /// 1-based line number.
    pub line: u32,
    /// The line, shortened, with no surrounding whitespace.
    pub text: String,
}

/// One answer from [`search_content`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchOutcome {
    pub hits: Vec<ContentHit>,
    /// How many files were opened or skipped as binary.
    pub scanned: usize,
    /// True when the ceiling on hits, files or bytes stopped the search.
    pub truncated: bool,
    /// How many entries the policy's deny list kept out of the walk, and therefore out of the hits.
    /// A count only; see [`FindOutcome::denied`].
    pub denied: usize,
}

/// One answer from [`read_lines`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LineRead {
    /// Portable spelling relative to the scope root.
    pub path: String,
    /// 1-based first line actually returned, or 0 when the range was past the end.
    pub first_line: u32,
    /// 1-based last line actually returned, or 0 when nothing was returned.
    pub last_line: u32,
    /// How many lines the whole file has.
    pub total_lines: u32,
    /// The returned lines, joined with `\n` even when the file uses CRLF.
    pub text: String,
    /// The 1-based line to continue at, when the file has more.
    pub next: Option<u32>,
    /// The encoding the file was decoded from.
    pub encoding: &'static str,
    /// `lf` or `crlf`, as the file is actually written.
    pub newline: &'static str,
    /// Fingerprint of the whole file, for a later revision-checked edit.
    pub revision: String,
}

/// One anchored replacement.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Edit {
    /// The exact text to replace. It must appear exactly once.
    pub find: String,
    /// What replaces it.
    pub replace: String,
}

impl Edit {
    pub fn new(find: impl Into<String>, replace: impl Into<String>) -> Edit {
        Edit {
            find: find.into(),
            replace: replace.into(),
        }
    }
}

/// One answer from [`apply_patch`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PatchOutcome {
    /// Portable spelling relative to the scope root.
    pub path: String,
    /// Fingerprint of the file after the change.
    pub revision: String,
    /// What changed, as a bounded unified diff.
    pub diff: String,
    /// How many edits were applied.
    pub applied: usize,
}

/// One build or test command this project itself declares, with a stable identity.
///
/// The list is detected from the project's own manifests, not proposed by a model: a task may run
/// what the project already says it runs, and nothing else. `id` is what a caller names; the
/// program and its arguments are fixed here so no argument can be invented at call time.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectCommand {
    /// Stable identity, for example `cargo-test`.
    pub id: &'static str,
    /// The program, found on `PATH`, never a shell.
    pub program: &'static str,
    /// The fixed arguments.
    pub args: &'static [&'static str],
    /// What a person reads: the manifest that declares it.
    pub declared_by: &'static str,
}

impl ProjectCommand {
    /// The command line, for the transcript, the approval question and the audit.
    pub fn line(&self) -> String {
        if self.args.is_empty() {
            return self.program.to_string();
        }
        format!("{} {}", self.program, self.args.join(" "))
    }
}

/// The projects this build knows how to build and test, in a fixed order.
///
/// Deliberately small and conventional: each entry is a command the project's own manifest already
/// describes, run without a shell and with no argument a caller supplies. A project whose manifests
/// are not here is not silently guessable — it simply has no known command, and the caller is told.
const KNOWN_COMMANDS: [ProjectCommand; 6] = [
    ProjectCommand {
        id: "cargo-test",
        program: "cargo",
        args: &["test", "--quiet"],
        declared_by: "Cargo.toml",
    },
    ProjectCommand {
        id: "cargo-build",
        program: "cargo",
        args: &["build", "--quiet"],
        declared_by: "Cargo.toml",
    },
    ProjectCommand {
        id: "make-test",
        program: "make",
        args: &["test"],
        declared_by: "Makefile",
    },
    ProjectCommand {
        id: "npm-test",
        program: "npm",
        args: &["test", "--silent"],
        declared_by: "package.json",
    },
    ProjectCommand {
        id: "pytest",
        program: "python3",
        args: &["-m", "pytest", "-q"],
        declared_by: "pyproject.toml",
    },
    ProjectCommand {
        id: "go-test",
        program: "go",
        args: &["test", "./..."],
        declared_by: "go.mod",
    },
];

/// The build and test commands this project declares, in a stable order.
///
/// A manifest at the root of a scope is evidence; a manifest deeper down is not, because running a
/// command in a subdirectory is a different decision than running it at the root the owner approved.
pub fn detect_commands(scope: &ProjectScope) -> Vec<ProjectCommand> {
    let mut commands: Vec<ProjectCommand> = Vec::new();
    for root in scope.roots() {
        for command in KNOWN_COMMANDS {
            if !root.join(command.declared_by).is_file() {
                continue;
            }
            if commands.iter().any(|known| known.id == command.id) {
                continue;
            }
            commands.push(command);
        }
    }
    commands
}

/// What one project command did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunOutcome {
    /// The command line that ran.
    pub command: String,
    /// The exit code, when the program exited by itself.
    pub exit_code: Option<i32>,
    /// True when the deadline stopped it.
    pub timed_out: bool,
    /// How long it ran, in milliseconds.
    pub elapsed_ms: u64,
    /// The beginning of standard output.
    pub stdout: String,
    /// The beginning of standard error.
    pub stderr: String,
    /// True when more output arrived than is quoted here.
    pub output_truncated: bool,
}

impl RunOutcome {
    /// True when the command finished by itself and reported success.
    pub fn succeeded(&self) -> bool {
        !self.timed_out && self.exit_code == Some(0)
    }
}

/// Run one of the project's own commands at the scope root.
///
/// No shell is involved: the program and its arguments are the ones [`detect_commands`] fixed, and
/// the working directory is the root the owner approved. Output is bounded, the run has a deadline,
/// and the answer says plainly which of those stopped it. Running a project's tests executes that
/// project's code — this function performs the effect; whether it may happen is the caller's policy
/// question, not this module's.
pub fn run_command(
    scope: &ProjectScope,
    commands: &[ProjectCommand],
    command: &str,
    timeout: std::time::Duration,
) -> Result<RunOutcome, DevError> {
    let Some(entry) = commands.iter().find(|known| known.id == command) else {
        let known: Vec<&str> = commands.iter().map(|known| known.id).collect();
        return Err(DevError::Invalid(format!(
            "“{command}” is not a command this project declares. Known: {}.",
            if known.is_empty() {
                "none".to_string()
            } else {
                known.join(", ")
            }
        )));
    };
    let root = scope.roots().first().cloned().ok_or_else(|| {
        DevError::Invalid("A project scope needs at least one folder.".to_string())
    })?;
    let timeout = timeout.clamp(
        std::time::Duration::from_secs(1),
        std::time::Duration::from_secs(MAX_COMMAND_SECONDS),
    );
    run_program(entry, &root, timeout)
}

/// Spawn, read both pipes in their own threads, enforce the deadline, and bound the answer.
fn run_program(
    entry: &ProjectCommand,
    root: &Path,
    timeout: std::time::Duration,
) -> Result<RunOutcome, DevError> {
    use std::io::Read;
    use std::process::{Command, Stdio};

    let mut child = Command::new(entry.program)
        .args(entry.args)
        .current_dir(root)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| {
            DevError::Invalid(format!("“{}” could not be started: {error}", entry.program))
        })?;
    let mut stdout = child.stdout.take();
    let mut stderr = child.stderr.take();
    let read = |pipe: Option<Box<dyn Read + Send>>| {
        std::thread::spawn(move || {
            let mut kept = Vec::new();
            let mut truncated = false;
            if let Some(mut pipe) = pipe {
                // Drain the pipe even after the cap, so a program that prints a flood is not left
                // blocked on a full pipe and waiting for a deadline it did not cause.
                let mut chunk = [0u8; 4096];
                loop {
                    match pipe.read(&mut chunk) {
                        Ok(0) | Err(_) => break,
                        Ok(read) => {
                            let room = (MAX_OUTPUT_BYTES + 1).saturating_sub(kept.len());
                            if room > 0 {
                                kept.extend_from_slice(&chunk[..read.min(room)]);
                            }
                            if read > room {
                                truncated = true;
                            }
                        }
                    }
                }
            }
            (kept, truncated)
        })
    };
    let stdout_reader = read(
        stdout
            .take()
            .map(|pipe| Box::new(pipe) as Box<dyn Read + Send>),
    );
    let stderr_reader = read(
        stderr
            .take()
            .map(|pipe| Box::new(pipe) as Box<dyn Read + Send>),
    );

    let started = std::time::Instant::now();
    let mut timed_out = false;
    let exit = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {}
            Err(error) => return Err(DevError::Io(error.to_string())),
        }
        if started.elapsed() >= timeout {
            timed_out = true;
            let _ = child.kill();
            let _ = child.wait();
            break None;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    };
    let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    let collect = |reader: std::thread::JoinHandle<(Vec<u8>, bool)>| {
        let (bytes, truncated) = reader.join().unwrap_or_default();
        let too_long = bytes.len() > MAX_OUTPUT_BYTES;
        let text = String::from_utf8_lossy(&bytes[..bytes.len().min(MAX_OUTPUT_BYTES)]).to_string();
        (text, truncated || too_long)
    };
    let (stdout, stdout_truncated) = collect(stdout_reader);
    let (stderr, stderr_truncated) = collect(stderr_reader);
    Ok(RunOutcome {
        command: entry.line(),
        exit_code: exit.and_then(|status| status.code()),
        timed_out,
        elapsed_ms,
        stdout,
        stderr,
        output_truncated: stdout_truncated || stderr_truncated,
    })
}

/// The fingerprint of a file's current bytes, which a patch must name back.
pub fn revision_of(path: impl AsRef<Path>) -> Result<String, DevError> {
    let path = path.as_ref();
    let bytes = std::fs::read(path).map_err(|_| DevError::NotFound {
        path: path.to_path_buf(),
    })?;
    Ok(hash_bytes(&bytes))
}

/// Find files by name inside the scope.
///
/// The pattern is a case-insensitive substring of the file name; an empty pattern lists what is
/// there. Hidden files are included — they are part of a project — but `.git` internals and links
/// are not walked, because they are not project source and a link is a way out of the scope.
pub fn find_files(
    scope: &ProjectScope,
    pattern: &str,
    limit: usize,
    denied: &DenySet,
) -> Result<FindOutcome, DevError> {
    let limit = limit.clamp(1, MAX_FIND_RESULTS);
    let needle = pattern.trim().to_ascii_lowercase();
    let mut files = Vec::new();
    let mut truncated = false;
    let mut denied_count = 0usize;
    walk(
        scope,
        denied,
        &mut |path, name, bytes| {
            if !needle.is_empty() && !name.to_ascii_lowercase().contains(&needle) {
                return true;
            }
            files.push(FoundFile {
                path: scope.portable(path),
                bytes,
            });
            if files.len() >= limit {
                truncated = true;
                return false;
            }
            true
        },
        &mut denied_count,
    )?;
    Ok(FindOutcome {
        files,
        truncated,
        denied: denied_count,
    })
}

/// Search the text of the files in the scope for an exact string.
///
/// The match is exact and case-sensitive, which is what a developer means by a search; the
/// snippet is shortened, and every ceiling that stopped the search is reported.
pub fn search_content(
    scope: &ProjectScope,
    query: &str,
    limit: usize,
    denied: &DenySet,
) -> Result<SearchOutcome, DevError> {
    if query.is_empty() {
        return Err(DevError::Invalid(
            "A content search needs something to look for.".to_string(),
        ));
    }
    let limit = limit.clamp(1, MAX_SEARCH_RESULTS);
    let mut outcome = SearchOutcome {
        hits: Vec::new(),
        scanned: 0,
        truncated: false,
        denied: 0,
    };
    let mut matching = |path: &Path, bytes: u64| -> bool {
        if outcome.scanned >= MAX_SCANNED_FILES {
            outcome.truncated = true;
            return false;
        }
        outcome.scanned += 1;
        if bytes > MAX_SCANNED_FILE_BYTES {
            outcome.truncated = true;
            return true;
        }
        let Ok(contents) = std::fs::read(path) else {
            return true;
        };
        if !looks_like_text(&contents[..contents.len().min(8192)]) {
            return true;
        }
        let (text, ..) = decode_text(&contents, "");
        for (index, line) in text.lines().enumerate() {
            if !line.contains(query) {
                continue;
            }
            outcome.hits.push(ContentHit {
                path: scope.portable(path),
                line: u32::try_from(index + 1).unwrap_or(u32::MAX),
                text: shortened_line(line),
            });
            if outcome.hits.len() >= limit {
                outcome.truncated = true;
                return false;
            }
        }
        true
    };
    let mut denied_count = 0usize;
    walk(
        scope,
        denied,
        &mut |path, _name, bytes| matching(path, bytes),
        &mut denied_count,
    )?;
    outcome.denied = denied_count;
    Ok(outcome)
}

/// Read a bounded range of lines from one file.
///
/// Lines are 1-based and inclusive. The answer says where to continue, how the file is written and
/// which revision it is, so a later edit can name exactly what it read.
pub fn read_lines(
    scope: &ProjectScope,
    path: impl AsRef<Path>,
    first_line: u32,
    count: usize,
) -> Result<LineRead, DevError> {
    let resolved = scope.resolve_existing(path.as_ref())?;
    let bytes = std::fs::read(&resolved).map_err(|error| DevError::Io(error.to_string()))?;
    if !looks_like_text(&bytes[..bytes.len().min(8192)]) {
        return Err(DevError::NotText { path: resolved });
    }
    if bytes.len() as u64 > MAX_SCANNED_FILE_BYTES {
        return Err(DevError::TooLarge {
            path: resolved,
            bytes: bytes.len() as u64,
        });
    }
    let (text, encoding, ..) = decode_text(&bytes, "");
    let newline = if text.contains("\r\n") { "crlf" } else { "lf" };
    let lines: Vec<&str> = text
        .lines()
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
        .collect();
    let total = u32::try_from(lines.len()).unwrap_or(u32::MAX);
    let first = first_line.max(1);
    let count = count.clamp(1, MAX_READ_LINES);
    let mut selected = String::new();
    let mut first_returned = 0;
    let mut last_returned = 0;
    if first <= total {
        for (index, line) in lines
            .iter()
            .enumerate()
            .skip(usize::try_from(first - 1).unwrap_or(usize::MAX))
            .take(count)
        {
            if !selected.is_empty() {
                if selected.len() + 1 + line.len() > MAX_READ_BYTES {
                    break;
                }
                selected.push('\n');
            } else if line.len() > MAX_READ_BYTES {
                selected.push_str(&line[..floor_boundary(line, MAX_READ_BYTES)]);
                first_returned = u32::try_from(index + 1).unwrap_or(u32::MAX);
                last_returned = first_returned;
                break;
            }
            selected.push_str(line);
            let number = u32::try_from(index + 1).unwrap_or(u32::MAX);
            if first_returned == 0 {
                first_returned = number;
            }
            last_returned = number;
        }
    }
    let next = if last_returned > 0 && last_returned < total {
        Some(last_returned + 1)
    } else {
        None
    };
    Ok(LineRead {
        path: scope.portable(&resolved),
        first_line: first_returned,
        last_line: last_returned,
        total_lines: total,
        text: selected,
        next,
        encoding,
        newline,
        revision: hash_bytes(&bytes),
    })
}

/// Apply anchored edits to one file, if it is still the revision the caller read.
///
/// Every edit must match exactly once, and the whole patch is refused if any of them does not; a
/// patch is never partially applied. The write goes through [`Transaction`], which takes and
/// verifies a backup in `backups` before it publishes anything.
pub fn apply_patch(
    scope: &ProjectScope,
    backups: impl AsRef<Path>,
    path: impl AsRef<Path>,
    expected_revision: &str,
    edits: &[Edit],
) -> Result<PatchOutcome, DevError> {
    let resolved = scope.resolve_existing(path.as_ref())?;
    if edits.is_empty() {
        return Err(DevError::Invalid(
            "A patch needs at least one edit.".to_string(),
        ));
    }
    if edits.len() > MAX_PATCH_EDITS {
        return Err(DevError::TooManyEdits { count: edits.len() });
    }
    for edit in edits {
        if edit.find.is_empty() {
            return Err(DevError::Invalid(
                "An edit needs the text it replaces.".to_string(),
            ));
        }
        if edit.find == edit.replace {
            return Err(DevError::NoChange);
        }
    }
    let bytes = std::fs::read(&resolved).map_err(|error| DevError::Io(error.to_string()))?;
    if !looks_like_text(&bytes[..bytes.len().min(8192)]) {
        return Err(DevError::NotText { path: resolved });
    }
    let (text, encoding, had_bom) = decode_text(&bytes, "");
    if encoding != "utf-8" {
        return Err(DevError::UnsupportedEncoding {
            path: resolved,
            encoding: encoding.to_string(),
        });
    }
    let current = hash_bytes(&bytes);
    if current != expected_revision {
        return Err(DevError::StaleRevision {
            path: resolved,
            expected: expected_revision.to_string(),
            current: current.clone(),
        });
    }

    let mut patched = text.clone();
    for edit in edits {
        let matches = patched.matches(edit.find.as_str()).count();
        match matches {
            0 => {
                return Err(DevError::MissingAnchor {
                    anchor: edit.find.clone(),
                });
            }
            1 => {
                patched = patched.replacen(edit.find.as_str(), edit.replace.as_str(), 1);
            }
            many => {
                return Err(DevError::AmbiguousAnchor {
                    anchor: edit.find.clone(),
                    matches: many,
                });
            }
        }
    }
    if patched == text {
        return Err(DevError::NoChange);
    }

    let mut new_bytes = Vec::with_capacity(bytes.len() + 64);
    if had_bom {
        new_bytes.extend_from_slice(b"\xEF\xBB\xBF");
    }
    new_bytes.extend_from_slice(patched.as_bytes());
    let diff = diff_lines(&text, &patched);

    // The transaction takes and verifies the backup, then publishes atomically, and re-checks this
    // exact revision at the rename so a concurrent edit cannot be overwritten.
    let mut transaction = Transaction::new(backups.as_ref(), "developer patch");
    transaction.add(Change::write(&resolved, new_bytes.clone()).require_version(current));
    transaction.prepare().map_err(|error| {
        if error.to_string().contains("changed") {
            DevError::StaleRevision {
                path: resolved.clone(),
                expected: expected_revision.to_string(),
                current: revision_of(&resolved).unwrap_or_default(),
            }
        } else {
            DevError::Io(error.to_string())
        }
    })?;
    transaction
        .apply()
        .map_err(|error| DevError::Io(error.to_string()))?;

    Ok(PatchOutcome {
        path: scope.portable(&resolved),
        revision: hash_bytes(&new_bytes),
        diff: render_diff(&diff),
        applied: edits.len(),
    })
}

/// Walk every file in the scope, without following a link, in a deterministic order.
///
/// `visit` receives the resolved path, the file name and its size, and returns whether to continue.
///
/// A path the policy's deny list protects is never descended into and never offered to `visit`: an
/// explicit deny wins over a grant, and a project rooted at a home directory must not let a search
/// read `~/.ssh` because the folder above it was granted. Each skipped entry is counted once — a
/// denied directory is one entry, and its contents are not enumerated at all — so the caller can say
/// that the policy kept something out without naming it.
fn walk(
    scope: &ProjectScope,
    denied: &DenySet,
    visit: &mut impl FnMut(&Path, &str, u64) -> bool,
    skipped: &mut usize,
) -> Result<(), DevError> {
    for root in scope.roots() {
        let mut pending: Vec<(PathBuf, usize)> = vec![(root.clone(), 0)];
        // Depth-first with children sorted, so two runs on the same tree answer the same way.
        while let Some((directory, depth)) = pending.pop() {
            if depth > MAX_DEPTH {
                continue;
            }
            let entries = match std::fs::read_dir(&directory) {
                Ok(entries) => entries,
                // A directory this process may not read is skipped rather than failing the whole
                // walk: a search that stops at the first permission error is not a search.
                Err(_) => continue,
            };
            let mut children: Vec<PathBuf> = Vec::new();
            for entry in entries.flatten() {
                let Ok(file_type) = entry.file_type() else {
                    continue;
                };
                if file_type.is_symlink() {
                    continue;
                }
                let path = entry.path();
                // Every component here came from a canonical root without following a link, so the
                // spelling is canonical and a prefix test against the resolved deny list is exact.
                if denied.denies(&path) {
                    *skipped += 1;
                    continue;
                }
                let name = entry.file_name().to_string_lossy().to_string();
                if file_type.is_dir() {
                    if name == ".git" {
                        continue;
                    }
                    children.push(path);
                    continue;
                }
                if !file_type.is_file() {
                    continue;
                }
                let bytes = entry.metadata().map(|meta| meta.len()).unwrap_or(0);
                if !visit(&path, &name, bytes) {
                    return Ok(());
                }
            }
            children.sort();
            // Push in reverse so the sorted order is the order they are visited.
            for child in children.into_iter().rev() {
                pending.push((child, depth + 1));
            }
        }
    }
    Ok(())
}

/// The longest prefix of `text` that is at most `limit` bytes and ends on a character boundary.
fn floor_boundary(text: &str, limit: usize) -> usize {
    let mut end = limit.min(text.len());
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    end
}

/// A matched line, shortened for a list.
fn shortened_line(line: &str) -> String {
    let trimmed = line.trim();
    if trimmed.chars().count() <= MAX_HIT_CHARS {
        return trimmed.to_string();
    }
    let mut shortened: String = trimmed.chars().take(MAX_HIT_CHARS - 1).collect();
    shortened.push('…');
    shortened
}

/// An anchor as a message can quote it without pasting a whole file.
fn shortened_anchor(anchor: &str) -> String {
    let flat = anchor.replace(['\n', '\r'], "⏎");
    if flat.chars().count() <= 80 {
        return flat;
    }
    let mut shortened: String = flat.chars().take(79).collect();
    shortened.push('…');
    shortened
}

/// A diff as a bounded block of text.
fn render_diff(diff: &Diff) -> String {
    let mut out = String::new();
    for line in &diff.lines {
        let rendered = match line {
            DiffLine::Same(text) => format!(" {text}"),
            DiffLine::Added(text) => format!("+{text}"),
            DiffLine::Removed(text) => format!("-{text}"),
            DiffLine::Skipped(count) => format!("…{count} unchanged lines"),
        };
        if out.len() + rendered.len() + 1 > MAX_READ_BYTES {
            out.push_str("… diff truncated\n");
            break;
        }
        out.push_str(&rendered);
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests;
