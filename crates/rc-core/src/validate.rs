//! Checking a file *before* it is written back (Phase 16.4, extended by 16.10c.4).
//!
//! An agent that "fixed" a JSON file by removing a comma has produced a change that looks plausible
//! in a diff and breaks the program that reads it. A reviewer can catch that by reading the diff
//! carefully; a parser catches it every time.
//!
//! Three rules shape this module:
//!
//! * **Parsers before programs.** JSON and TOML are parsed in-process; a file type we cannot parse
//!   returns [`Verdict::Unknown`], which is honest rather than reassuring.
//! * **A program only where the parser lives only in a program.** A shell source needs the real
//!   parser, so [`plan`] offers exactly one child process per file type from the fixed table below,
//!   in a mode that *parses* rather than runs, and only when that program is installed. The
//!   application obtains its own approval before starting one (see [`external`]).
//! * **Never a red light by accident.** A file with an unknown extension, or a format we cannot
//!   check, is `Unknown`/`Unsupported`, not `Broken` — a false alarm on a valid file would train the
//!   user to ignore the warning, which is worse than not having one.
//!
//! A passing check means "this parses". It does not mean the change is correct, and nothing in this
//! module ever executes the analyzed file.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

pub mod external;

/// How long a child process may run, and how much of its output is kept.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    pub timeout: std::time::Duration,
    pub output_bytes: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            timeout: std::time::Duration::from_secs(5),
            output_bytes: 8 * 1024,
        }
    }
}

/// A cancellation flag shared with a running check.
///
/// A check is bounded anyway; this is what makes "stop now" possible instead of waiting out the
/// deadline, and it is cheap enough for the interface to hold one per run.
#[derive(Clone, Debug, Default)]
pub struct Cancel(Arc<AtomicBool>);

impl Cancel {
    pub fn new() -> Cancel {
        Cancel::default()
    }

    /// Ask the running check to stop. It kills and reaps the child.
    pub fn cancel(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

/// What one validation attempt concluded.
///
/// The distinction that matters for honesty is between a check that *ran and passed*, one that ran
/// and failed, one that could not run at all, and one that does not exist for this file type. A
/// missing check is never reported as a pass.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The candidate parsed. `detail` says what checked it and how long it took.
    Passed { detail: String },
    /// The candidate did not parse, with the checker's own words.
    Failed { detail: String },
    /// No check exists for this kind of file.
    Unsupported { reason: String },
    /// A check exists but could not run here (missing program, no scratch space).
    Unavailable { reason: String },
    /// The candidate was not the reviewed version, so any verdict would describe other bytes.
    Stale { reason: String },
    /// The owner stopped the check.
    Cancelled,
    /// The check exceeded its deadline and was killed.
    TimedOut { seconds: u64 },
}

impl Outcome {
    /// True only when a check actually ran and passed.
    pub fn is_passed(&self) -> bool {
        matches!(self, Outcome::Passed { .. })
    }

    /// A short, localized-neutral label for a review row.
    pub fn label(&self) -> &'static str {
        match self {
            Outcome::Passed { .. } => "check passed",
            Outcome::Failed { .. } => "check failed",
            Outcome::Unsupported { .. } => "no check for this file type",
            Outcome::Unavailable { .. } => "check unavailable",
            Outcome::Stale { .. } => "check describes an older version",
            Outcome::Cancelled => "check cancelled",
            Outcome::TimedOut { .. } => "check timed out",
        }
    }

    /// The detail line, when there is one.
    pub fn detail(&self) -> Option<&str> {
        match self {
            Outcome::Passed { detail } | Outcome::Failed { detail } => Some(detail),
            Outcome::Unsupported { reason }
            | Outcome::Unavailable { reason }
            | Outcome::Stale { reason } => Some(reason),
            Outcome::Cancelled | Outcome::TimedOut { .. } => None,
        }
    }
}

/// One syntax-only child process this application is willing to run.
///
/// The table is fixed in code. It is not read from configuration, a plugin manifest or the project,
/// because a project that can name the validator can make validation run its code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExternalCheck {
    /// What the owner is shown before approving: the command and its parse-only mode.
    pub name: &'static str,
    pub program: &'static str,
    pub args: &'static [&'static str],
    /// File extensions this check applies to, lower case, without the dot.
    pub extensions: &'static [&'static str],
    /// Why this is a parse and not a run. Shown next to the result.
    pub reason: &'static str,
}

/// The complete list of external checks, in the order they are offered.
///
/// Every row must parse only. `bash -n` reads a script without running it, `node --check` parses
/// without evaluating, and the Python row compiles the source instead of importing it.
pub const EXTERNAL_CHECKS: &[ExternalCheck] = &[
    ExternalCheck {
        name: "bash -n",
        program: "bash",
        args: &["-n", "{candidate}"],
        extensions: &["sh", "bash"],
        reason: "reads the script without running it",
    },
    ExternalCheck {
        name: "node --check",
        program: "node",
        args: &["--check", "{candidate}"],
        extensions: &["js", "cjs"],
        reason: "parses the source without evaluating it",
    },
    ExternalCheck {
        name: "python3 compile",
        program: "python3",
        args: &[
            "-B",
            "-c",
            "import sys;compile(open(sys.argv[1],'rb').read(),sys.argv[1],'exec')",
            "{candidate}",
        ],
        extensions: &["py"],
        reason: "compiles the source without importing it",
    },
];

/// What can be done to check one candidate.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ValidationPlan {
    /// A parser this application runs itself: deterministic, in-process, nothing executed.
    BuiltIn { kind: &'static str },
    /// A syntax-only child process that needs its own approval.
    External(&'static ExternalCheck),
    /// Nothing applies to this file type.
    Unsupported { reason: String },
}

impl ValidationPlan {
    /// True when running this plan starts a program and therefore needs separate approval.
    pub fn needs_approval(&self) -> bool {
        matches!(self, ValidationPlan::External(_))
    }

    /// Why the offered check parses rather than runs, shown beside the approval.
    pub fn parse_only_reason(&self) -> Option<&'static str> {
        match self {
            ValidationPlan::External(check) => Some(check.reason),
            _ => None,
        }
    }

    /// The operation the owner is asked to approve, or `None` for an in-process parse.
    pub fn command_line(&self) -> Option<String> {
        match self {
            ValidationPlan::External(check) => Some(format!(
                "{} {} <candidate>",
                check.program,
                check.args.join(" ")
            )),
            _ => None,
        }
    }
}

/// Which plan applies to `path`, using the process PATH to see what is installed.
pub fn plan(path: &Path) -> ValidationPlan {
    plan_with(path, &|program| external::find_program(program).is_some())
}

/// The same decision with the availability question injected, so it can be tested without
/// installing or removing tools.
pub fn plan_with(path: &Path, available: &dyn Fn(&str) -> bool) -> ValidationPlan {
    if let Some(kind) = kind_of(path) {
        return ValidationPlan::BuiltIn { kind };
    }
    let extension = path
        .extension()
        .map(|extension| extension.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    if let Some(check) = EXTERNAL_CHECKS
        .iter()
        .find(|check| check.extensions.contains(&extension.as_str()))
    {
        return if available(check.program) {
            ValidationPlan::External(check)
        } else {
            ValidationPlan::Unsupported {
                reason: format!(
                    "{} would parse this file, but {} is not installed",
                    check.name, check.program
                ),
            }
        };
    }
    ValidationPlan::Unsupported {
        reason: if extension.is_empty() {
            "this file has no extension to choose a check from".to_string()
        } else {
            format!("no syntax check is offered for .{extension} files")
        },
    }
}

/// Run `plan` against the candidate.
///
/// `bytes` are the exact bytes the review is showing and `file` is where those bytes are staged. An
/// in-process parser reads `bytes`, so it can never describe a file that changed underneath; an
/// external check reads `file` and refuses when its digest is no longer the reviewed one.
pub fn run(
    plan: &ValidationPlan,
    file: &Path,
    bytes: &[u8],
    limits: &Limits,
    cancel: &Cancel,
) -> Outcome {
    match plan {
        ValidationPlan::BuiltIn { kind } => match check(file, bytes) {
            Verdict::Valid => Outcome::Passed {
                detail: format!("{kind} parsed by this application; nothing was executed"),
            },
            Verdict::Broken(message) => Outcome::Failed { detail: message },
            // `kind_of` selected this plan, so this cannot happen; saying "no check" is still the
            // honest answer if it ever does.
            Verdict::Unknown => Outcome::Unsupported {
                reason: format!("no in-process parser for {kind}"),
            },
        },
        ValidationPlan::External(check) => external::run(
            check,
            file,
            &crate::transaction::hash_bytes(bytes),
            limits,
            cancel,
        ),
        ValidationPlan::Unsupported { reason } => Outcome::Unsupported {
            reason: reason.clone(),
        },
    }
}

/// What a validator concluded about a file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// The file parses.
    Valid,
    /// The file does not parse, with the parser's own message.
    Broken(String),
    /// There is no validator for this kind of file.
    Unknown,
}

impl Verdict {
    pub fn is_broken(&self) -> bool {
        matches!(self, Verdict::Broken(_))
    }

    /// Short text for a review row.
    pub fn label(&self) -> &'static str {
        match self {
            Verdict::Valid => "syntax ok",
            Verdict::Broken(_) => "syntax error",
            Verdict::Unknown => "",
        }
    }
}

/// Which validator a path gets, from its extension.
pub fn kind_of(path: &Path) -> Option<&'static str> {
    let extension = path
        .extension()
        .map(|extension| extension.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    match extension.as_str() {
        "json" => Some("json"),
        "toml" => Some("toml"),
        "ini" | "cfg" | "conf" => Some("toml"),
        _ => None,
    }
}

/// Validate `bytes` as the kind of file `path` looks like.
pub fn check(path: &Path, bytes: &[u8]) -> Verdict {
    let Some(kind) = kind_of(path) else {
        return Verdict::Unknown;
    };
    // A file that is not text cannot be parsed as either format; saying so beats a parser error
    // about a byte range.
    let Ok(text) = std::str::from_utf8(bytes) else {
        return Verdict::Broken("the file is not valid UTF-8".to_string());
    };
    match kind {
        "json" => match serde_json::from_str::<serde_json::Value>(text) {
            Ok(_) => Verdict::Valid,
            Err(error) => Verdict::Broken(format!("JSON: {error}")),
        },
        "toml" => match toml::from_str::<toml::Value>(text) {
            Ok(_) => Verdict::Valid,
            Err(error) => Verdict::Broken(format!("TOML: {error}")),
        },
        _ => Verdict::Unknown,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn check_text(name: &str, text: &str) -> Verdict {
        check(&PathBuf::from(name), text.as_bytes())
    }

    #[test]
    fn valid_json_and_toml_pass() {
        assert_eq!(check_text("a.json", "{\"a\": 1}"), Verdict::Valid);
        assert_eq!(check_text("a.toml", "a = 1\n"), Verdict::Valid);
        // The usual configuration extensions are treated as TOML, which is what we write.
        assert_eq!(check_text("rc.conf", "a = 1\n"), Verdict::Valid);
        assert_eq!(check_text("settings.ini", "a = 1\n"), Verdict::Valid);
    }

    #[test]
    fn a_broken_file_is_reported_with_the_parsers_own_words() {
        let verdict = check_text("broken.json", "{\"a\": 1,}");
        match verdict {
            Verdict::Broken(message) => {
                assert!(message.starts_with("JSON:"), "{message}");
                assert!(!message.is_empty());
            }
            other => panic!("expected a broken verdict, got {other:?}"),
        }
        // TOML and JSON are told apart, so the caller can say which format failed.
        match check_text("broken.toml", "a = ") {
            Verdict::Broken(message) => assert!(message.starts_with("TOML:"), "{message}"),
            other => panic!("expected a broken verdict, got {other:?}"),
        }
    }

    #[test]
    fn a_kind_of_file_we_cannot_check_is_unknown_not_broken() {
        // Silence beats a false alarm: an unvalidated report must not train the user to ignore it.
        assert_eq!(check_text("main.rs", "fn main() {}"), Verdict::Unknown);
        assert_eq!(check_text("notes.txt", "hello"), Verdict::Unknown);
        assert_eq!(check_text("no-extension", "hello"), Verdict::Unknown);
        assert!(kind_of(&PathBuf::from("a.json")).is_some());
        assert!(kind_of(&PathBuf::from("a.rs")).is_none());
    }

    #[test]
    fn a_binary_file_with_a_json_extension_is_broken_not_a_panic() {
        let verdict = check(&PathBuf::from("weird.json"), &[0xff, 0xfe, 0x00]);
        match verdict {
            Verdict::Broken(message) => assert!(message.contains("UTF-8"), "{message}"),
            other => panic!("expected a broken verdict, got {other:?}"),
        }
    }

    #[test]
    fn the_plan_prefers_a_parser_and_offers_a_program_only_when_it_is_installed() {
        let path = |name: &str| std::path::PathBuf::from(name);
        let everything = |_: &str| true;
        let nothing = |_: &str| false;
        // A format this application parses needs no program at all.
        assert_eq!(
            plan_with(&path("settings.json"), &nothing),
            ValidationPlan::BuiltIn { kind: "json" }
        );
        assert!(!plan_with(&path("settings.toml"), &everything).needs_approval());
        // A script is offered through its parser, but only when that parser exists.
        let offered = plan_with(&path("deploy.sh"), &everything);
        assert!(offered.needs_approval(), "{offered:?}");
        assert!(
            offered
                .command_line()
                .is_some_and(|line| line.contains("bash -n")),
            "{offered:?}"
        );
        match plan_with(&path("deploy.sh"), &nothing) {
            ValidationPlan::Unsupported { reason } => {
                assert!(reason.contains("not installed"), "{reason}")
            }
            other => panic!("expected an unsupported plan, got {other:?}"),
        }
        // A type nothing checks says so, and does not pretend to have run.
        match plan_with(&path("notes.txt"), &everything) {
            ValidationPlan::Unsupported { reason } => assert!(reason.contains(".txt"), "{reason}"),
            other => panic!("expected an unsupported plan, got {other:?}"),
        }
    }

    #[test]
    fn a_built_in_check_runs_in_process_and_reports_what_it_did() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("settings.json");
        std::fs::write(&file, "{\"a\": 1}").unwrap();
        let passed = run(
            &ValidationPlan::BuiltIn { kind: "json" },
            &file,
            b"{\"a\": 1}",
            &Limits::default(),
            &Cancel::new(),
        );
        assert!(passed.is_passed(), "{passed:?}");
        assert!(passed.detail().unwrap().contains("nothing was executed"));
        let failed = run(
            &ValidationPlan::BuiltIn { kind: "json" },
            &file,
            b"{\"a\": 1,}",
            &Limits::default(),
            &Cancel::new(),
        );
        match failed {
            Outcome::Failed { detail } => assert!(detail.starts_with("JSON:"), "{detail}"),
            other => panic!("expected a failure, got {other:?}"),
        }
    }

    #[test]
    fn an_unsupported_plan_never_reports_a_pass() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("notes.txt");
        std::fs::write(&file, "hello").unwrap();
        let outcome = run(
            &plan_with(&file, &|_: &str| false),
            &file,
            b"hello",
            &Limits::default(),
            &Cancel::new(),
        );
        assert!(!outcome.is_passed());
        assert!(
            matches!(outcome, Outcome::Unsupported { .. }),
            "{outcome:?}"
        );
        assert_eq!(outcome.label(), "no check for this file type");
    }

    #[test]
    fn a_cancelled_check_is_not_a_pass_and_not_a_failure() {
        let cancel = Cancel::new();
        cancel.cancel();
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("deploy.sh");
        std::fs::write(&file, "echo hi\n").unwrap();
        let outcome = run(
            &plan_with(&file, &|_: &str| true),
            &file,
            b"echo hi\n",
            &Limits::default(),
            &cancel,
        );
        assert_eq!(outcome, Outcome::Cancelled);
        assert!(!outcome.is_passed());
    }

    #[test]
    fn the_labels_fit_a_review_row() {
        assert_eq!(Verdict::Valid.label(), "syntax ok");
        assert_eq!(Verdict::Broken("x".to_string()).label(), "syntax error");
        assert_eq!(Verdict::Unknown.label(), "");
        assert!(Verdict::Broken("x".to_string()).is_broken());
        assert!(!Verdict::Valid.is_broken());
    }
}
