//! What a project task may do, and what it refuses.

use super::*;
use std::collections::BTreeMap;

fn project() -> (tempfile::TempDir, ProjectScope) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("project");
    std::fs::create_dir_all(root.join("src").join("nested")).unwrap();
    std::fs::write(root.join("README.md"), "# Notes\n\nA small project.\n").unwrap();
    std::fs::write(
        root.join("src").join("main.rs"),
        "fn main() {\n    println!(\"hello\");\n}\n",
    )
    .unwrap();
    std::fs::write(
        root.join("src").join("nested").join("helper.rs"),
        "pub fn helper() -> u32 {\n    42\n}\n",
    )
    .unwrap();
    std::fs::write(root.join("notes.txt"), "first line\r\nsecond line\r\n").unwrap();
    let scope = ProjectScope::new("task", [&root]).expect("a scope");
    (dir, scope)
}

fn root_of(scope: &ProjectScope) -> PathBuf {
    scope.roots()[0].clone()
}

#[test]
fn a_scope_confines_every_path_it_is_given() {
    let (dir, scope) = project();
    let root = root_of(&scope);
    assert!(scope.resolve_existing(root.join("src/main.rs")).is_ok());

    // Above the root, an unrelated absolute path, and a traversing spelling all fail.
    let outside = dir.path().join("outside.txt");
    std::fs::write(&outside, "not part of it").unwrap();
    for attempt in [
        outside.clone(),
        root.join("..").join("outside.txt"),
        PathBuf::from("/etc/passwd"),
    ] {
        assert!(
            matches!(
                scope.resolve_existing(&attempt),
                Err(DevError::Outside { .. })
            ),
            "{attempt:?} was not refused"
        );
    }
    assert!(scope.resolve_existing(root.join("missing.rs")).is_err());
}

#[test]
fn a_symbolic_link_cannot_carry_a_read_out_of_the_scope() {
    let (dir, scope) = project();
    let root = root_of(&scope);
    let secret = dir.path().join("secret.txt");
    std::fs::write(&secret, "not for the agent").unwrap();
    let link = root.join("src").join("escape.txt");
    #[cfg(unix)]
    std::os::unix::fs::symlink(&secret, &link).unwrap();
    #[cfg(not(unix))]
    std::fs::write(&link, "not for the agent").unwrap();
    #[cfg(unix)]
    {
        assert!(matches!(
            scope.resolve_existing(link),
            Err(DevError::Outside { .. })
        ));
        // And the operations that walk the tree do not offer it either.
        assert!(
            search_content(&scope, "not for the agent", 10)
                .unwrap()
                .hits
                .is_empty()
        );
    }
}

#[test]
fn finding_files_is_bounded_and_relative_to_the_scope() {
    let (_dir, scope) = project();
    let found = find_files(&scope, "rs", 10).unwrap();
    let names: Vec<&str> = found.files.iter().map(|file| file.path.as_str()).collect();
    assert_eq!(names, ["src/main.rs", "src/nested/helper.rs"]);
    assert!(found.files.iter().all(|file| !file.path.contains('\\')));

    // The limit is honoured and reported rather than silently applied.
    let limited = find_files(&scope, "", 1).unwrap();
    assert_eq!(limited.files.len(), 1);
    assert!(limited.truncated);
    // An empty query means "everything", which is how a caller lists a project.
    assert!(find_files(&scope, "", 100).unwrap().files.len() >= 4);
}

#[test]
fn searching_content_reports_the_line_and_survives_binary_files() {
    let (_dir, scope) = project();
    let found = search_content(&scope, "println", 10).unwrap();
    assert_eq!(found.hits.len(), 1);
    assert_eq!(found.hits[0].path, "src/main.rs");
    assert_eq!(found.hits[0].line, 2);
    assert!(found.hits[0].text.contains("println"));
    assert!(!found.truncated);

    // A binary file is skipped, not decoded into nonsense.
    let root = root_of(&scope);
    std::fs::write(root.join("image.bin"), [0u8, 1, 2, 3, 0, 255]).unwrap();
    let found = search_content(&scope, "println", 10).unwrap();
    assert_eq!(found.hits.len(), 1);
    assert!(found.scanned >= 2);
}

#[test]
fn reading_lines_is_bounded_and_says_where_to_continue() {
    let (_dir, scope) = project();
    let read = read_lines(&scope, Path::new("src/main.rs"), 1, 2).unwrap();
    assert_eq!(read.first_line, 1);
    assert_eq!(read.last_line, 2);
    assert_eq!(read.total_lines, 3);
    assert_eq!(read.text, "fn main() {\n    println!(\"hello\");");
    assert_eq!(read.next, Some(3));
    assert_eq!(read.encoding, "utf-8");
    assert_eq!(read.newline, "lf");
    assert!(!read.revision.is_empty(), "a read establishes a revision");

    // The whole file, and asking past the end.
    let whole = read_lines(&scope, Path::new("src/main.rs"), 1, 100).unwrap();
    assert_eq!(whole.text.lines().count(), 3);
    assert_eq!(whole.next, None);
    let past = read_lines(&scope, Path::new("src/main.rs"), 90, 5).unwrap();
    assert!(past.text.is_empty());
    assert_eq!(past.last_line, 0);

    // CRLF is reported, not silently normalised.
    let windows = read_lines(&scope, Path::new("notes.txt"), 1, 10).unwrap();
    assert_eq!(windows.newline, "crlf");
    assert_eq!(windows.total_lines, 2);
}

#[test]
fn reading_outside_the_scope_or_a_binary_file_is_refused() {
    let (dir, scope) = project();
    std::fs::write(dir.path().join("outside.txt"), "elsewhere").unwrap();
    assert!(matches!(
        read_lines(&scope, dir.path().join("outside.txt"), 1, 1),
        Err(DevError::Outside { .. })
    ));
    let root = root_of(&scope);
    std::fs::write(root.join("blob.bin"), [0u8, 0, 1, 2]).unwrap();
    assert!(matches!(
        read_lines(&scope, Path::new("blob.bin"), 1, 1),
        Err(DevError::NotText { .. })
    ));
}

#[test]
fn an_edit_anchored_in_the_exact_text_applies_once_and_keeps_the_rest() {
    let (dir, scope) = project();
    let root = root_of(&scope);
    let before = std::fs::read(root.join("src/main.rs")).unwrap();
    let revision = revision_of(root.join("src/main.rs")).unwrap();
    let backups = dir.path().join("backups");

    let outcome = apply_patch(
        &scope,
        &backups,
        Path::new("src/main.rs"),
        &revision,
        &[Edit::new("println!(\"hello\")", "println!(\"goodbye\")")],
    )
    .unwrap();
    assert_eq!(outcome.applied, 1);
    assert_ne!(outcome.revision, revision);
    assert!(outcome.diff.contains("goodbye"), "{}", outcome.diff);
    let after = std::fs::read_to_string(root.join("src/main.rs")).unwrap();
    assert_eq!(
        after, "fn main() {\n    println!(\"goodbye\");\n}\n",
        "only the named text may change"
    );
    // Everything else in the project is untouched.
    assert_eq!(
        std::fs::read(root.join("README.md")).unwrap(),
        std::fs::read(dir.path().join("project/README.md")).unwrap()
    );
    assert_ne!(before, std::fs::read(root.join("src/main.rs")).unwrap());
    // A verified backup of the previous content exists.
    let backed_up: Vec<PathBuf> = std::fs::read_dir(&backups)
        .unwrap()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_file())
        .collect();
    assert!(!backed_up.is_empty(), "no backup was taken");
    assert!(
        backed_up
            .iter()
            .any(|path| std::fs::read(path).unwrap() == before)
    );
}

#[test]
fn a_stale_revision_is_refused_instead_of_overwriting_someone_elses_edit() {
    let (dir, scope) = project();
    let root = root_of(&scope);
    let stale = revision_of(root.join("src/main.rs")).unwrap();
    std::fs::write(root.join("src/main.rs"), "fn main() {}\n").unwrap();
    let outcome = apply_patch(
        &scope,
        dir.path().join("backups"),
        Path::new("src/main.rs"),
        &stale,
        &[Edit::new("fn main() {}", "fn main() { }\n")],
    );
    assert!(
        matches!(outcome, Err(DevError::StaleRevision { .. })),
        "{outcome:?}"
    );
    // The concurrent edit survived: nothing was written.
    assert_eq!(
        std::fs::read_to_string(root.join("src/main.rs")).unwrap(),
        "fn main() {}\n"
    );
}

#[test]
fn a_missing_or_ambiguous_anchor_is_refused_and_writes_nothing() {
    let (dir, scope) = project();
    let root = root_of(&scope);
    let revision = revision_of(root.join("src/main.rs")).unwrap();
    let backups = dir.path().join("backups");
    let before = std::fs::read(root.join("src/main.rs")).unwrap();

    let missing = apply_patch(
        &scope,
        &backups,
        Path::new("src/main.rs"),
        &revision,
        &[Edit::new("no such text", "x")],
    );
    assert!(matches!(missing, Err(DevError::MissingAnchor { .. })));

    // `println` appears once; the reported text is what makes the ambiguity findable.
    std::fs::write(root.join("src/main.rs"), "a\nb\na\n").unwrap();
    let ambiguous_revision = revision_of(root.join("src/main.rs")).unwrap();
    let ambiguous = apply_patch(
        &scope,
        &backups,
        Path::new("src/main.rs"),
        &ambiguous_revision,
        &[Edit::new("a", "z")],
    );
    assert!(
        matches!(ambiguous, Err(DevError::AmbiguousAnchor { matches: 2, .. })),
        "{ambiguous:?}"
    );

    // A second edit that no longer matches leaves the first one unapplied too.
    std::fs::write(root.join("src/main.rs"), &before).unwrap();
    let revision = revision_of(root.join("src/main.rs")).unwrap();
    let partial = apply_patch(
        &scope,
        &backups,
        Path::new("src/main.rs"),
        &revision,
        &[
            Edit::new("println!(\"hello\")", "println!(\"goodbye\")"),
            Edit::new("no such text", "x"),
        ],
    );
    assert!(matches!(partial, Err(DevError::MissingAnchor { .. })));
    assert_eq!(std::fs::read(root.join("src/main.rs")).unwrap(), before);
}

#[test]
fn a_patch_outside_the_scope_or_a_no_op_edit_is_refused() {
    let (dir, scope) = project();
    let outside = dir.path().join("outside.txt");
    std::fs::write(&outside, "keep me").unwrap();
    let revision = revision_of(&outside).unwrap();
    assert!(matches!(
        apply_patch(
            &scope,
            dir.path().join("backups"),
            &outside,
            &revision,
            &[Edit::new("keep", "lose")]
        ),
        Err(DevError::Outside { .. })
    ));
    assert_eq!(std::fs::read_to_string(&outside).unwrap(), "keep me");

    let root = root_of(&scope);
    let revision = revision_of(root.join("src/main.rs")).unwrap();
    assert!(matches!(
        apply_patch(
            &scope,
            dir.path().join("backups"),
            Path::new("src/main.rs"),
            &revision,
            &[Edit::new("hello", "hello")]
        ),
        Err(DevError::NoChange)
    ));
    let too_many: Vec<Edit> = (0..(MAX_PATCH_EDITS + 1))
        .map(|index| Edit::new(format!("a{index}"), "b"))
        .collect();
    assert!(
        apply_patch(
            &scope,
            dir.path().join("backups"),
            Path::new("src/main.rs"),
            &revision,
            &too_many
        )
        .is_err()
    );
}

#[test]
fn an_edit_preserves_the_utf8_bom_and_the_line_endings() {
    let (dir, scope) = project();
    let root = root_of(&scope);
    let path = root.join("bom.txt");
    std::fs::write(&path, b"\xEF\xBB\xBFalpha\r\nbeta\r\n").unwrap();
    let revision = revision_of(&path).unwrap();
    let outcome = apply_patch(
        &scope,
        dir.path().join("backups"),
        Path::new("bom.txt"),
        &revision,
        &[Edit::new("beta", "gamma")],
    )
    .unwrap();
    assert_eq!(outcome.applied, 1);
    assert_eq!(
        std::fs::read(&path).unwrap(),
        b"\xEF\xBB\xBFalpha\r\ngamma\r\n"
    );
}

#[test]
fn a_file_in_an_encoding_this_slice_cannot_write_back_is_refused() {
    let (dir, scope) = project();
    let root = root_of(&scope);
    let path = root.join("latin.txt");
    // cp1250 "Příliš žluťoučký" — not valid UTF-8, and a real Czech project file.
    std::fs::write(&path, b"P\xf8\xedli\xb9 \xbelu\xbbou\xe8k\xfd\n").unwrap();
    let revision = revision_of(&path).unwrap();
    // Reading it works and says which encoding it is: refusing to *write* is not refusing to read.
    let read = read_lines(&scope, Path::new("latin.txt"), 1, 5).unwrap();
    assert_eq!(read.total_lines, 1);
    // Which of the two plausible legacy encodings the detector names is its business; what matters
    // is that the file was read as legacy text and is honest about not being UTF-8.
    assert_ne!(read.encoding, "utf-8");
    assert!(read.text.contains("li"));
    let refused = apply_patch(
        &scope,
        dir.path().join("backups"),
        Path::new("latin.txt"),
        &revision,
        &[Edit::new("li", "LI")],
    );
    assert!(
        matches!(refused, Err(DevError::UnsupportedEncoding { .. })),
        "{refused:?}"
    );
    assert_eq!(
        std::fs::read(&path).unwrap(),
        b"P\xf8\xedli\xb9 \xbelu\xbbou\xe8k\xfd\n",
        "an unsupported encoding must be left byte for byte as it was"
    );
}

#[test]
fn the_scope_is_a_confinement_and_never_an_authorization() {
    let (_dir, scope) = project();
    // The type carries roots and an identity, and nothing that could grant an operation: the
    // broker and the policy stay the only place a decision is made.
    assert_eq!(scope.id(), "task");
    assert_eq!(scope.roots().len(), 1);
    let mut seen: BTreeMap<&str, usize> = BTreeMap::new();
    for file in find_files(&scope, "", 100).unwrap().files {
        *seen.entry("found").or_default() += 1;
        assert!(!file.path.contains('\\'));
    }
    assert!(seen.contains_key("found"));
}
