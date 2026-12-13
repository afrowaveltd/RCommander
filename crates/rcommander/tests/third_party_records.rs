//! The records in `Docs/ThirdParty/` are a promise, not a folder of leftovers.
//!
//! A component whose source is compiled into the binary must have a notice that a
//! person can read and that matches what the project shipped. These tests check that
//! promise's consistency: the declared file exists, is not empty, matches its SHA-256
//! and contains the stated markers. They also check that the build features which make
//! libgit2 and libssh2 bundled are still present, so a change to the dependency graph
//! cannot silently leave a stale notice behind.
//!
//! This is not a completeness proof. `Docs/ThirdParty/README.md` states the scope.

use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

#[derive(Debug, Deserialize)]
struct Records {
    #[serde(default)]
    component: Vec<Component>,
}

#[derive(Debug, Deserialize)]
struct Component {
    name: String,
    version: String,
    license: String,
    record: String,
    sha256: String,
    bundled_by: String,
    enabled_by: String,
    source: String,
    #[serde(default)]
    must_contain: Vec<String>,
}

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn records() -> Records {
    let path = root().join("Docs/ThirdParty/records.toml");
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("cannot read {}: {error}", path.display()));
    toml::from_str(&text).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

#[test]
fn every_declared_record_exists_matches_its_digest_and_contains_its_markers() {
    let records = records();
    assert!(
        !records.component.is_empty(),
        "the manifest lists no components"
    );

    let mut names = BTreeSet::new();
    for component in &records.component {
        assert!(
            names.insert(component.name.clone()),
            "duplicate record for {}",
            component.name
        );
        for (field, value) in [
            ("name", &component.name),
            ("version", &component.version),
            ("license", &component.license),
            ("record", &component.record),
            ("sha256", &component.sha256),
            ("bundled_by", &component.bundled_by),
            ("enabled_by", &component.enabled_by),
            ("source", &component.source),
        ] {
            assert!(
                !value.trim().is_empty(),
                "{} has no {field}",
                component.name
            );
        }
        // The record is a file in this directory, never a path that can escape it.
        assert!(
            !component.record.contains('/')
                && !component.record.contains('\\')
                && component.record != ".."
                && component.record != ".",
            "{} names a record outside Docs/ThirdParty: {}",
            component.name,
            component.record
        );
        let path = root().join("Docs/ThirdParty").join(&component.record);
        let bytes = std::fs::read(&path).unwrap_or_else(|error| {
            panic!(
                "{}: cannot read {}: {error}",
                component.name,
                path.display()
            )
        });
        assert!(
            !bytes.is_empty(),
            "{}: {} is empty",
            component.name,
            path.display()
        );
        let digest = format!("{:x}", Sha256::digest(&bytes));
        assert_eq!(
            digest, component.sha256,
            "{}: the notice changed since it was recorded",
            component.name
        );
        let text = String::from_utf8_lossy(&bytes);
        assert!(
            !component.must_contain.is_empty(),
            "{} declares no marker",
            component.name
        );
        for marker in &component.must_contain {
            assert!(
                text.contains(marker.as_str()),
                "{}: the notice does not contain {marker:?}",
                component.name
            );
        }
        // A source link is shown to a person; it has to be a web page.
        assert!(
            component.source.starts_with("https://") || component.source.starts_with("http://"),
            "{}: source is not a web link: {}",
            component.name,
            component.source
        );
    }
}

#[test]
fn the_components_the_build_vendors_are_the_ones_with_records() {
    let records = records();
    let names: BTreeSet<&str> = records
        .component
        .iter()
        .map(|component| component.name.as_str())
        .collect();

    // libgit2 is compiled from the source carried by libgit2-sys because both crates
    // select its vendored feature. If that changes, the record must be reviewed.
    for crate_toml in ["crates/rc-git/Cargo.toml", "crates/rcommander/Cargo.toml"] {
        let text = std::fs::read_to_string(root().join(crate_toml)).expect(crate_toml);
        assert!(
            text.contains("vendored-libgit2"),
            "{crate_toml} no longer vendors libgit2"
        );
    }
    assert!(
        names.contains("libgit2"),
        "libgit2 is vendored but has no notice record"
    );

    // SFTP is the libssh2 path; the sys crate builds its bundled source unless the
    // operator explicitly asks for a system copy.
    let remote =
        std::fs::read_to_string(root().join("crates/rc-remote/Cargo.toml")).expect("rc-remote");
    assert!(
        remote.contains("ssh2"),
        "rc-remote no longer depends on ssh2"
    );
    assert!(
        remote.contains("sftp"),
        "rc-remote no longer exposes the sftp feature"
    );
    assert!(
        names.contains("libssh2"),
        "libssh2 is built for SFTP but has no notice record"
    );
}
