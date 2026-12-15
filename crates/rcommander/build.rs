//! Embed the identity of the build that produced the binary.
//!
//! The label exists so a person testing an artifact can say *which* artifact it is. It is
//! deliberately computed here, at build time, and not fetched at startup: a file manager must not
//! need the network (or a Git checkout) merely to report its own provenance.
//!
//! Environment overrides let a release job supply the authoritative values:
//!
//! * `RCOMMANDER_BUILD_SHA` — full commit id; skips the Git lookup.
//! * `RCOMMANDER_BUILD_DIRTY` — `clean`, `dirty` or `unknown`; with an explicit SHA the default is
//!   `clean`, because a release job that pins a commit is asserting it built that commit.
//! * `RCOMMANDER_BUILD_SEQUENCE` — the distribution's build sequence, e.g. `7`.
//! * `RCOMMANDER_BUILD_CHANNEL` — the phase, `alpha` by default.
//! * `SOURCE_DATE_EPOCH` — the build timestamp, for reproducible builds.
//!
//! Without overrides the values come from the local Git checkout; a tree without Git still builds,
//! reporting `unknown` rather than inventing a commit.

use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

fn git(args: &[&str]) -> Option<String> {
    let output = Command::new("git").args(args).output().ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_string())
}

fn env(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

/// Keep a token that can sit in a label without quoting: ASCII letters, digits, `.`, `_`, `-`.
fn token(value: Option<String>) -> Option<String> {
    let value = value?;
    let cleaned: String = value
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        .collect();
    (!cleaned.is_empty()).then_some(cleaned)
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    for name in [
        "RCOMMANDER_BUILD_SHA",
        "RCOMMANDER_BUILD_DIRTY",
        "RCOMMANDER_BUILD_SEQUENCE",
        "RCOMMANDER_BUILD_CHANNEL",
        "SOURCE_DATE_EPOCH",
    ] {
        println!("cargo:rerun-if-env-changed={name}");
    }
    // A commit changes HEAD; staging changes the index. Cargo's normal source watch already covers
    // source edits, so these two keep the reported commit and dirtiness from silently going stale.
    if let Some(path) = git(&["rev-parse", "--git-path", "HEAD"]) {
        println!("cargo:rerun-if-changed={path}");
    }
    if let Some(path) = git(&["rev-parse", "--git-path", "index"]) {
        println!("cargo:rerun-if-changed={path}");
    }

    let pinned_sha = env("RCOMMANDER_BUILD_SHA");
    let sha = pinned_sha
        .clone()
        .or_else(|| git(&["rev-parse", "HEAD"]))
        .filter(|sha| !sha.is_empty())
        .unwrap_or_else(|| "unknown".to_string());

    let dirtiness = match env("RCOMMANDER_BUILD_DIRTY").as_deref() {
        Some("1" | "dirty" | "true") => "dirty",
        Some("0" | "clean" | "false") => "clean",
        Some(_) => "unknown",
        // A pinned SHA says which commit the job *intended* to build; it does not say the tree was
        // clean. Ask the checkout, and let a job that builds from an archive pass `clean` itself.
        None => match git(&["status", "--porcelain", "--untracked-files=no"]) {
            Some(changes) if changes.is_empty() => "clean",
            Some(_) => "dirty",
            None => "unknown",
        },
    };

    let epoch = env("SOURCE_DATE_EPOCH")
        .and_then(|value| value.parse::<u64>().ok())
        .or_else(|| {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .ok()
                .map(|duration| duration.as_secs())
        })
        .unwrap_or(0);

    let sequence = token(env("RCOMMANDER_BUILD_SEQUENCE"));
    let channel = token(env("RCOMMANDER_BUILD_CHANNEL")).unwrap_or_else(|| "alpha".to_string());

    println!("cargo:rustc-env=RCOMMANDER_BUILD_EPOCH={epoch}");
    println!("cargo:rustc-env=RCOMMANDER_BUILD_SHA={sha}");
    println!("cargo:rustc-env=RCOMMANDER_BUILD_DIRTY={dirtiness}");
    println!(
        "cargo:rustc-env=RCOMMANDER_BUILD_SEQUENCE={}",
        sequence.unwrap_or_default()
    );
    println!("cargo:rustc-env=RCOMMANDER_BUILD_CHANNEL={channel}");
}
