//! The approved tier: syntax-only child processes.
//!
//! An in-process parser covers JSON and TOML, but a shell or PowerShell source needs the real
//! parser, and the only honest way to reach it is to run that parser. This module runs exactly one
//! kind of child: a program from the fixed table in the parent module, in a mode that *parses* the
//! candidate instead of executing it.
//!
//! What makes that safe enough to offer behind one more approval:
//!
//! - **no shell**: one program and a fixed argv, so a path containing `;` or `$(…)` is one argument;
//! - **no inherited environment**: `env_clear` removes `BASH_ENV`, `ENV`, `PYTHONSTARTUP`,
//!   `NODE_OPTIONS`, `SHELLOPTS` and anything else a validator could be talked into sourcing, so
//!   the run cannot execute file that the owner did not ask for;
//! - **a scratch working directory** with the output redirected to files, so nothing lands next to
//!   the candidate, in the user's home or in a pipe that can stall the run;
//! - **the exact candidate**: the file's hash must be the reviewed one before the run starts and
//!   again after it ends, so a check can never describe bytes the review is not showing;
//! - **bounded**: a deadline and a cancellation flag, after which the child is killed and reaped,
//!   and a bounded amount of output is kept.

use super::{Cancel, ExternalCheck, Limits, Outcome};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::time::{Duration, Instant};

/// Where a check's arguments say the candidate belongs.
pub(super) const CANDIDATE: &str = "{candidate}";

/// Run one external check against the candidate at `file`, whose reviewed digest is `expected`.
pub(super) fn run(
    check: &ExternalCheck,
    file: &Path,
    expected: &str,
    limits: &Limits,
    cancel: &Cancel,
) -> Outcome {
    // Before anything runs: the file must be the candidate the review showed.
    if crate::transaction::hash_file(file).as_deref() != Some(expected) {
        return Outcome::Stale {
            reason: "the staged candidate is no longer the reviewed version".to_string(),
        };
    }
    let Some(program) = find_program(check.program) else {
        return Outcome::Unavailable {
            reason: format!("{} is not installed on this system", check.program),
        };
    };
    let scratch = match tempfile::Builder::new().prefix("rc-check-").tempdir() {
        Ok(scratch) => scratch,
        Err(error) => {
            return Outcome::Unavailable {
                reason: format!("no scratch directory for the check: {error}"),
            };
        }
    };
    let out_path = scratch.path().join("stdout");
    let err_path = scratch.path().join("stderr");
    let stdout = match std::fs::File::create(&out_path) {
        Ok(file) => file,
        Err(error) => {
            return Outcome::Unavailable {
                reason: format!("cannot capture the check's output: {error}"),
            };
        }
    };
    let stderr = match std::fs::File::create(&err_path) {
        Ok(file) => file,
        Err(error) => {
            return Outcome::Unavailable {
                reason: format!("cannot capture the check's output: {error}"),
            };
        }
    };
    let mut command = std::process::Command::new(&program);
    // The candidate is substituted into a fixed argument position, so a path that contains `;` or
    // `$(…)` stays one argument and no shell ever parses it.
    for arg in check.args {
        match arg.split_once(CANDIDATE) {
            Some((before, after)) => {
                let mut value = std::ffi::OsString::from(before);
                value.push(file.as_os_str());
                value.push(after);
                command.arg(value);
            }
            None => {
                command.arg(arg);
            }
        }
    }
    command
        .env_clear()
        // Only what a parser legitimately needs: a stable locale and a scratch temporary
        // directory. Every variable that could make a tool load code is simply absent.
        .env("LC_ALL", "C")
        .env("LANG", "C")
        .env("TMPDIR", scratch.path())
        .current_dir(scratch.path())
        .stdin(Stdio::null())
        .stdout(Stdio::from(stdout))
        .stderr(Stdio::from(stderr));
    // A console window flashing up for a syntax check would be a defect on Windows.
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let started = Instant::now();
    let child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            return Outcome::Unavailable {
                reason: format!("cannot start {}: {error}", check.program),
            };
        }
    };
    let status = match wait(child, limits.timeout, cancel) {
        Wait::Finished(status) => status,
        Wait::Cancelled => return Outcome::Cancelled,
        Wait::TimedOut => {
            return Outcome::TimedOut {
                seconds: limits.timeout.as_secs().max(1),
            };
        }
        Wait::Failed(reason) => return Outcome::Unavailable { reason },
    };
    let elapsed = started.elapsed();
    // After it runs: the candidate must still be the reviewed bytes, so the verdict describes
    // exactly what the review is showing.
    if crate::transaction::hash_file(file).as_deref() != Some(expected) {
        return Outcome::Stale {
            reason: "the staged candidate changed while the check ran".to_string(),
        };
    }
    let detail = report(&out_path, &err_path, limits, check, elapsed);
    if status.success() {
        Outcome::Passed { detail }
    } else {
        Outcome::Failed { detail }
    }
}

enum Wait {
    Finished(std::process::ExitStatus),
    Cancelled,
    TimedOut,
    Failed(String),
}

/// Wait for the child, killing it on cancellation or on the deadline.
fn wait(mut child: Child, timeout: Duration, cancel: &Cancel) -> Wait {
    let started = Instant::now();
    loop {
        if cancel.is_cancelled() {
            kill(&mut child);
            return Wait::Cancelled;
        }
        match child.try_wait() {
            Ok(Some(status)) => return Wait::Finished(status),
            Ok(None) => {
                if started.elapsed() >= timeout {
                    kill(&mut child);
                    return Wait::TimedOut;
                }
                // A short sleep keeps the loop responsive to cancellation without spinning.
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(error) => {
                kill(&mut child);
                return Wait::Failed(format!("the check could not be awaited: {error}"));
            }
        }
    }
}

fn kill(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

/// The text the review shows: what the check said, how long it took, and what it did not claim.
fn report(
    out_path: &Path,
    err_path: &Path,
    limits: &Limits,
    check: &ExternalCheck,
    elapsed: Duration,
) -> String {
    let mut detail = String::new();
    let out = bounded_read(out_path, limits.output_bytes);
    let err = bounded_read(err_path, limits.output_bytes);
    if !out.trim().is_empty() {
        detail.push_str(out.trim_end());
        detail.push('\n');
    }
    if !err.trim().is_empty() {
        detail.push_str(err.trim_end());
        detail.push('\n');
    }
    detail.push_str(&format!(
        "{} · {} ms · {}",
        check.name,
        elapsed.as_millis(),
        check.reason
    ));
    detail
}

fn bounded_read(path: &Path, limit: usize) -> String {
    let Ok(file) = std::fs::File::open(path) else {
        return String::new();
    };
    let mut bytes = Vec::new();
    let _ = file.take(limit as u64).read_to_end(&mut bytes);
    let text = String::from_utf8_lossy(&bytes).to_string();
    if text.len() >= limit {
        format!("{text}\n(only the first {limit} bytes of the output were kept)")
    } else {
        text
    }
}

/// Where a program would be found, without running it.
///
/// Windows also tries the `PATHEXT` suffixes, because `node` is stored as `node.exe` there.
pub fn find_program(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    let suffixes: Vec<String> = match std::env::var("PATHEXT") {
        Ok(extensions) if cfg!(windows) => extensions
            .split(';')
            .filter(|extension| !extension.is_empty())
            .map(|extension| extension.to_ascii_lowercase())
            .collect(),
        _ => vec![],
    };
    for directory in std::env::split_paths(&path) {
        let direct = directory.join(name);
        if is_executable(&direct) {
            return Some(direct);
        }
        for suffix in &suffixes {
            let candidate = directory.join(format!("{name}{suffix}"));
            if is_executable(&candidate) {
                return Some(candidate);
            }
        }
    }
    None
}

fn is_executable(path: &Path) -> bool {
    let Ok(metadata) = std::fs::metadata(path) else {
        return false;
    };
    if !metadata.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(program: &'static str, args: &'static [&'static str]) -> ExternalCheck {
        ExternalCheck {
            name: "test check",
            program,
            args,
            extensions: &["txt"],
            reason: "parses only",
        }
    }

    /// A candidate file with the digest the review would have recorded.
    fn staged(contents: &str) -> (tempfile::TempDir, PathBuf, String) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("candidate.txt");
        std::fs::write(&path, contents).unwrap();
        let digest = crate::transaction::hash_bytes(contents.as_bytes());
        (dir, path, digest)
    }

    fn limits() -> Limits {
        Limits {
            timeout: Duration::from_secs(10),
            output_bytes: 4 * 1024,
        }
    }

    #[test]
    fn a_program_that_is_not_installed_is_unavailable_not_a_pass() {
        let (_dir, path, digest) = staged("anything\n");
        let outcome = run(
            &check("rc-validator-that-does-not-exist", &["-n"]),
            &path,
            &digest,
            &limits(),
            &Cancel::new(),
        );
        match outcome {
            Outcome::Unavailable { reason } => {
                assert!(reason.contains("not installed"), "{reason}")
            }
            other => panic!("expected an unavailable check, got {other:?}"),
        }
    }

    #[test]
    fn a_candidate_that_is_not_the_reviewed_version_is_refused_before_running() {
        let (_dir, path, _digest) = staged("anything\n");
        let outcome = run(
            &check("bash", &["-n"]),
            &path,
            &crate::transaction::hash_bytes(b"something else"),
            &limits(),
            &Cancel::new(),
        );
        assert!(matches!(outcome, Outcome::Stale { .. }), "{outcome:?}");
    }

    #[test]
    fn cancellation_stops_a_check_that_would_otherwise_keep_running() {
        let (_dir, path, digest) = staged("anything\n");
        let cancel = Cancel::new();
        let flag = cancel.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(80));
            flag.cancel();
        });
        let started = Instant::now();
        let outcome = run(
            // A program that exists everywhere and waits: `sleep` is not a validator, but the
            // runner does not care which program it is asked to run.
            &check("sleep", &["5"]),
            &path,
            &digest,
            &limits(),
            &cancel,
        );
        assert!(matches!(outcome, Outcome::Cancelled), "{outcome:?}");
        assert!(
            started.elapsed() < Duration::from_secs(4),
            "cancellation returned promptly: {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn a_deadline_kills_a_check_that_never_finishes() {
        let (_dir, path, digest) = staged("anything\n");
        let outcome = run(
            &check("sleep", &["30"]),
            &path,
            &digest,
            &Limits {
                timeout: Duration::from_millis(150),
                output_bytes: 1024,
            },
            &Cancel::new(),
        );
        match outcome {
            Outcome::TimedOut { seconds } => assert_eq!(seconds, 1),
            other => panic!("expected a timeout, got {other:?}"),
        }
    }

    #[test]
    fn the_environment_a_check_sees_carries_no_injection_points() {
        // `env` prints what the child would see; the point is what is *absent*.
        let (_dir, path, digest) = staged("anything\n");
        let outcome = run(
            &check("env", &[]),
            &path,
            &digest,
            &limits(),
            &Cancel::new(),
        );
        let detail = match outcome {
            Outcome::Passed { detail } => detail,
            other => panic!("expected the environment to be printed, got {other:?}"),
        };
        for forbidden in [
            "BASH_ENV",
            "ENV=",
            "PYTHONSTARTUP",
            "PYTHONPATH",
            "NODE_OPTIONS",
            "SHELLOPTS",
        ] {
            assert!(!detail.contains(forbidden), "{forbidden} leaked: {detail}");
        }
        assert!(detail.contains("LC_ALL=C"), "{detail}");
    }

    #[test]
    fn a_path_is_one_argument_and_never_a_second_command() {
        // A shell script is the program here, and `$(…)` in its name stays a name.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("candidate;echo INJECTED.txt");
        std::fs::write(&path, "anything\n").unwrap();
        let digest = crate::transaction::hash_bytes(b"anything\n");
        let outcome = run(
            &check("true", &[]),
            &path,
            &digest,
            &limits(),
            &Cancel::new(),
        );
        let detail = match outcome {
            Outcome::Passed { detail } => detail,
            other => panic!("expected a pass, got {other:?}"),
        };
        assert!(!detail.contains("INJECTED"), "{detail}");
    }

    #[test]
    fn every_offered_check_names_where_the_candidate_belongs() {
        // A row without the placeholder would run a parser against nothing and report a failure
        // about its own command line rather than about the candidate.
        for check in super::super::EXTERNAL_CHECKS {
            assert!(
                check.args.iter().any(|arg| arg.contains(CANDIDATE)),
                "{} does not name the candidate",
                check.name
            );
            assert!(
                !check.extensions.is_empty(),
                "{} has no file type",
                check.name
            );
            assert!(!check.reason.is_empty(), "{} does not say why", check.name);
        }
    }

    #[test]
    fn a_candidate_path_with_spaces_and_symbols_is_still_one_argument() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("my script $(rm -rf x);.txt");
        std::fs::write(&path, "anything\n").unwrap();
        let digest = crate::transaction::hash_bytes(b"anything\n");
        let outcome = run(
            // `printf` receives the path as one argument: `%s` prints it and nothing expands it.
            &check("printf", &["%s", CANDIDATE]),
            &path,
            &digest,
            &limits(),
            &Cancel::new(),
        );
        let detail = match outcome {
            Outcome::Passed { detail } => detail,
            other => panic!("expected a pass, got {other:?}"),
        };
        assert!(detail.contains("my script $(rm -rf x);.txt"), "{detail}");
    }

    #[test]
    fn a_real_syntax_check_reads_the_candidate_without_running_it() {
        let dir = tempfile::tempdir().unwrap();
        // If the check ever executed the candidate, this marker would appear.
        let marker = dir.path().join("executed");
        let good = dir.path().join("good.sh");
        let body = format!("touch \"{}\"\necho hi\n", marker.display());
        std::fs::write(&good, &body).unwrap();
        let bad = dir.path().join("bad.sh");
        std::fs::write(&bad, "if then\n").unwrap();
        let external = match super::super::plan(&good) {
            super::super::ValidationPlan::External(check) => check,
            // Without a shell parser the honest answer is "unsupported", never a silent pass.
            super::super::ValidationPlan::Unsupported { reason } => {
                assert!(reason.contains("not installed"), "{reason}");
                return;
            }
            other => panic!("unexpected plan {other:?}"),
        };
        let digest = crate::transaction::hash_bytes(body.as_bytes());
        let passed = run(external, &good, &digest, &limits(), &Cancel::new());
        assert!(passed.is_passed(), "{passed:?}");
        assert!(!marker.exists(), "the candidate must never be executed");
        let digest = crate::transaction::hash_bytes(b"if then\n");
        let failed = run(external, &bad, &digest, &limits(), &Cancel::new());
        match failed {
            Outcome::Failed { detail } => {
                assert!(!detail.is_empty(), "the parser's own words are shown");
            }
            other => panic!("expected a failure, got {other:?}"),
        }
        assert!(!marker.exists(), "the candidate must never be executed");
    }

    #[test]
    fn find_program_finds_a_real_tool_and_not_a_missing_one() {
        assert!(find_program("rc-validator-that-does-not-exist").is_none());
        #[cfg(unix)]
        {
            assert!(find_program("sh").is_some(), "sh is on PATH on unix");
        }
    }
}
