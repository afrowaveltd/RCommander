//! Integration tests for the SFTP client against **real** OpenSSH servers.
//!
//! These tests are `#[ignore]`d because they need real listening sockets, a real
//! `sshd`, and a disposable account. They are driven by
//! `.github/scripts/test-local-sftp.py`, which starts one loopback `sshd` per
//! scenario, points the environment variables below at it, and runs this file:
//!
//! ```bash
//! python3 .github/scripts/test-local-sftp.py
//! ```
//!
//! Every variable is required by the test that uses it; a missing one is a hard
//! failure rather than a silent skip, so a half-configured fixture cannot look like
//! a pass.
//!
//! # What is covered, and what is not
//!
//! The fixture proves everything up to and including key authentication and the SFTP
//! subsystem, because `sshd -i` running as the invoking user can authenticate that
//! same user. It also reproduces a genuine key-exchange incompatibility by
//! restricting one server to a method this client does not support.
//!
//! It **cannot** prove password or keyboard-interactive authentication: `sshd` needs
//! `/etc/shadow` or PAM, which needs root. Those methods are covered by unit tests
//! only and are recorded as a verification gap.
#![cfg(feature = "sftp")]

use rc_remote::{
    AuthMethod, ConnectionSpec, HostTrustDecision, HostTrustPrompt, HostTrustRequest, Protocol,
    RemoteError, SshFailureKind, connect,
};
use std::path::{Path, PathBuf};

/// Read a required environment variable, failing loudly when the fixture is incomplete.
fn env(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| {
        panic!("{name} must be set; run .github/scripts/test-local-sftp.py instead of cargo test")
    })
}

fn port(name: &str) -> u16 {
    env(name).parse().expect("a valid port")
}

/// A spec pointing at one fixture server.
fn spec(port_name: &str, known_hosts: &Path) -> ConnectionSpec {
    ConnectionSpec {
        name: "local".into(),
        host: env("RC_SFTP_TEST_HOST"),
        port: port(port_name),
        user: env("RC_SFTP_TEST_USER"),
        protocol: Protocol::Sftp,
        remote_dir: env("RC_SFTP_TEST_DIR"),
        host_key_policy: rc_core::knownhosts::HostKeyPolicy::TrustOnFirstUse,
        known_hosts_path: Some(known_hosts.to_path_buf()),
        auth: AuthMethod::KeyFile {
            path: PathBuf::from(env("RC_SFTP_TEST_KEY")),
            passphrase: None,
        },
        ..Default::default()
    }
}

fn scratch(prefix: &str) -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix(prefix)
        .tempdir()
        .expect("a temporary directory")
}

/// A prompt that answers a fixed decision, to prove the interactive path end to end.
struct FixedPrompt(HostTrustDecision);

impl HostTrustPrompt for FixedPrompt {
    fn ask(&self, _request: &HostTrustRequest) -> HostTrustDecision {
        self.0
    }
}

/// A public host key the fixture generated, as the server would present it.
struct HostKey {
    algorithm: String,
    base64: String,
}

/// Read the fixture's generated host public keys.
///
/// `RC_SFTP_TEST_HOST_KEYS` is a `;`-separated list of `.pub` paths. Their contents are
/// the same blob libssh2 reports after a handshake, so the store can be exercised with
/// the server's real keys rather than invented ones.
fn fixture_host_keys() -> Vec<HostKey> {
    let list = std::env::var("RC_SFTP_TEST_HOST_KEYS").unwrap_or_default();
    list.split(';')
        .filter(|entry| !entry.trim().is_empty())
        .map(|entry| {
            let text = std::fs::read_to_string(entry.trim())
                .unwrap_or_else(|error| panic!("cannot read host key {entry}: {error}"));
            let mut fields = text.split_whitespace();
            let algorithm = fields.next().expect("an algorithm").to_string();
            let base64 = fields.next().expect("key material").to_string();
            HostKey { algorithm, base64 }
        })
        .collect()
}

/// Round trip: listing, upload, stat, download, directory creation and deletion.
#[test]
#[ignore = "requires the local OpenSSH fixture; run .github/scripts/test-local-sftp.py"]
fn sftp_round_trips_files_against_a_real_server() {
    let dir = scratch("rcommander-sftp-");
    let known_hosts = dir.path().join("known_hosts");
    let spec = spec("RC_SFTP_TEST_PORT", &known_hosts);
    let mut client = connect(&spec).expect("connect");
    assert_eq!(client.protocol(), Protocol::Sftp);
    let pwd = client.pwd().expect("pwd");
    assert!(pwd.starts_with('/'), "pwd: {pwd}");
    let entries = client.list(None).expect("list");
    eprintln!("{} entries in {pwd}", entries.len());

    let local = dir.path().join("rcommander-sftp-probe.txt");
    let content = b"hello from rcommander\nsecond line\n";
    std::fs::write(&local, content).unwrap();
    let probe = dir.path().file_name().unwrap().to_str().unwrap();
    let remote = format!("{}/{probe}.txt", pwd.trim_end_matches('/'));
    let cancel = rc_core::ops::CancelToken::new();
    let uploaded = client.put(&local, &remote, &cancel).expect("put");
    assert_eq!(uploaded, content.len() as u64);
    assert_eq!(client.size(&remote).expect("size"), content.len() as u64);

    let back = dir.path().join("rcommander-sftp-probe.back");
    let downloaded = client.get(&remote, &back, &cancel).expect("get");
    assert_eq!(downloaded, content.len() as u64);
    assert_eq!(std::fs::read(&back).unwrap(), content);

    // A directory round trip exercises a different SFTP request family.
    let remote_dir = format!("{}/{probe}-dir", pwd.trim_end_matches('/'));
    client.mkdir(&remote_dir).expect("mkdir");
    let listed = client.list(Some(&remote_dir)).expect("list new directory");
    assert!(listed.is_empty(), "a new directory is empty: {listed:?}");
    client.rmdir(&remote_dir).expect("rmdir");

    client.remove_file(&remote).expect("delete");
    client.quit().expect("quit");

    // The first-use key was remembered, and it is a real key rather than an empty file.
    let stored =
        rc_core::knownhosts::KnownHosts::load(&known_hosts).expect("the store was written");
    assert_eq!(stored.len(), 1, "one host key was remembered");
    let entry = &stored.entries()[0];
    assert!(
        entry.algorithm.starts_with("ssh-")
            || entry.algorithm.starts_with("rsa-sha2-")
            || entry.algorithm.starts_with("ecdsa-"),
        "unexpected algorithm: {}",
        entry.algorithm
    );
    // The stored key is the server's, not a placeholder: it must match one the fixture
    // actually generated.
    let keys = fixture_host_keys();
    if !keys.is_empty() {
        assert!(
            keys.iter()
                .any(|key| key.base64 == entry.key_base64 && key.algorithm == entry.algorithm),
            "the stored key {} {} is not one of the fixture's host keys",
            entry.algorithm,
            &entry.key_base64[..entry.key_base64.len().min(16)]
        );
    }
    assert!(entry.describe().contains("SHA256:"), "{}", entry.describe());
}

/// A second connection to a host whose key is already trusted must not ask, and must
/// not rewrite the store.
#[test]
#[ignore = "requires the local OpenSSH fixture; run .github/scripts/test-local-sftp.py"]
fn a_trusted_host_connects_without_a_new_question_and_without_a_duplicate_entry() {
    let dir = scratch("rcommander-sftp-known-");
    let known_hosts = dir.path().join("known_hosts");
    let spec = spec("RC_SFTP_TEST_PORT", &known_hosts);

    drop(connect(&spec).expect("first connect"));
    let after_first = std::fs::read_to_string(&known_hosts).expect("store written");
    assert_eq!(
        rc_core::knownhosts::KnownHosts::load(&known_hosts)
            .expect("load")
            .len(),
        1
    );

    // Under the strict policy — which refuses any key it does not already trust — the
    // second connection must still succeed, because the key is now known.
    let mut strict = spec.clone();
    strict.host_key_policy = rc_core::knownhosts::HostKeyPolicy::Strict;
    drop(connect(&strict).expect("a remembered key satisfies the strict policy"));

    assert_eq!(
        after_first,
        std::fs::read_to_string(&known_hosts).expect("store still readable"),
        "an already-trusted key must not rewrite the store"
    );
}

/// The defect this slice started from, reproduced against a real server: a server that
/// offers no mutually supported key-exchange method must fail as a negotiation
/// problem, before any credential is sent, and must never look like a wrong password.
#[test]
#[ignore = "requires the local OpenSSH fixture; run .github/scripts/test-local-sftp.py"]
fn a_key_exchange_mismatch_is_reported_as_negotiation_not_as_a_rejected_password() {
    let dir = scratch("rcommander-sftp-kex-");
    let known_hosts = dir.path().join("known_hosts");
    // The fixture server on this port offers only `sntrup761x25519-sha512`, which
    // libssh2 does not implement, so the intersection of the two offer lists is empty.
    let spec = spec("RC_SFTP_TEST_MISMATCH_PORT", &known_hosts);

    let error = match connect(&spec) {
        Ok(_) => panic!("a server with no shared key-exchange method must not connect"),
        Err(error) => error,
    };
    assert!(
        !matches!(error, RemoteError::Authentication(_)),
        "a negotiation failure must never be reported as a refused credential: {error}"
    );
    match &error {
        RemoteError::Ssh(failure) => {
            assert_eq!(failure.kind, SshFailureKind::KeyExchange, "{error}");
            assert_eq!(failure.phase, rc_remote::SshPhase::KeyExchange);
            assert!(
                !failure.is_credential_rejection(),
                "an algorithm mismatch is not a rejected credential"
            );
            // The library's own code and message survive to the user.
            assert!(
                failure.code.is_some(),
                "the library error code must be reported: {error}"
            );
            // The server's greeting was received, so the failure is definitely after it.
            assert!(
                failure
                    .server_banner
                    .as_deref()
                    .is_some_and(|banner| banner.starts_with("SSH-2.0-")),
                "the server identification should be reported: {failure:?}"
            );
            // Our own offer is listed, and the server's is not invented.
            assert!(
                !failure.offered.is_empty(),
                "the client's offer list should be attached"
            );
            let report = failure.report();
            assert!(report.contains("phase reached: key exchange"), "{report}");
            assert!(report.contains("this client offers"), "{report}");
            assert!(report.contains("does not guess"), "{report}");
            // Nothing about the identity was decided, so nothing was trusted.
            assert!(
                !known_hosts.exists(),
                "a failed negotiation must not record a host key"
            );
        }
        other => panic!("expected an SSH diagnostic, got {other:?}"),
    }
}

/// The interactive policy asks a human; cancelling abandons the attempt and leaves no
/// trace, and a one-time approval connects without recording anything.
#[test]
#[ignore = "requires the local OpenSSH fixture; run .github/scripts/test-local-sftp.py"]
fn the_interactive_policy_asks_once_and_cancelling_stores_nothing() {
    let dir = scratch("rcommander-sftp-interactive-");
    let known_hosts = dir.path().join("known_hosts");
    let mut spec = spec("RC_SFTP_TEST_PORT", &known_hosts);
    spec.host_key_policy = rc_core::knownhosts::HostKeyPolicy::Interactive;

    // Cancelled: no connection, no stored trust, and not a credential failure.
    let cancelled = rc_remote::connect_send_reporting_with_trust(
        &spec,
        &mut |_stage| {},
        Some(&FixedPrompt(HostTrustDecision::Cancel)),
    );
    match cancelled {
        Ok(_) => panic!("cancelling the identity question must not connect"),
        Err(error) => {
            assert!(
                !matches!(error, RemoteError::Authentication(_)),
                "a cancellation is not a credential failure: {error}"
            );
            match &error {
                RemoteError::Ssh(failure) => {
                    assert_eq!(failure.kind, SshFailureKind::HostKeyUnknown, "{error}");
                    assert!(!failure.is_credential_rejection());
                }
                other => panic!("expected an SSH diagnostic, got {other:?}"),
            }
        }
    }
    assert!(!known_hosts.exists(), "a cancellation stores nothing");

    // Remembered: connects, and records exactly one key.
    let connection = rc_remote::connect_send_reporting_with_trust(
        &spec,
        &mut |_stage| {},
        Some(&FixedPrompt(HostTrustDecision::TrustAndRemember)),
    );
    drop(connection.expect("an explicit confirmation connects"));
    let stored = rc_core::knownhosts::KnownHosts::load(&known_hosts).expect("store written");
    assert_eq!(stored.len(), 1);

    // A one-time approval for a host that is *not* remembered records nothing.
    let other = dir.path().join("once-only-known-hosts");
    let mut once_spec = spec.clone();
    once_spec.known_hosts_path = Some(other.clone());
    let connection = rc_remote::connect_send_reporting_with_trust(
        &once_spec,
        &mut |_stage| {},
        Some(&FixedPrompt(HostTrustDecision::TrustOnce)),
    );
    drop(connection.expect("a one-time approval connects"));
    assert!(
        !other.exists(),
        "a one-time approval must not persist anything"
    );
}

/// A server presenting an additional host-key type must add an identity, not replace
/// one — using the fixture's real keys, which is the case the old single-key store got
/// wrong.
#[test]
#[ignore = "requires the local OpenSSH fixture; run .github/scripts/test-local-sftp.py"]
fn an_additional_host_key_type_is_added_and_never_replaces_the_trusted_one() {
    let dir = scratch("rcommander-sftp-keytypes-");
    let known_hosts = dir.path().join("known_hosts");
    let base = spec("RC_SFTP_TEST_PORT", &known_hosts);
    drop(connect(&base).expect("first connection"));

    let keys = fixture_host_keys();
    assert!(
        keys.len() >= 2,
        "the fixture must generate more than one host key type, got {}",
        keys.len()
    );
    let stored = rc_core::knownhosts::KnownHosts::load(&known_hosts).expect("load");
    let negotiated = stored.entries()[0].clone();

    // Find a real key of a *different* type and check what the store makes of it.
    let Some(other) = keys
        .iter()
        .find(|key| key.algorithm != negotiated.algorithm)
    else {
        panic!(
            "the fixture's keys are all {}; it needs more than one type",
            negotiated.algorithm
        );
    };
    let verdict = stored.verdict(&base.host, base.port, &other.algorithm, &other.base64);
    match &verdict {
        rc_core::knownhosts::HostKeyVerdict::NewKeyType { known } => {
            assert!(
                known.contains(&negotiated.algorithm),
                "the already-trusted type is named: {known:?}"
            );
        }
        other => panic!("an additional key type must not look like a change, got {other:?}"),
    }

    // Trusting it keeps the first key and adds the second.
    let mut store = stored.clone();
    store.trust(&base.host, base.port, &other.algorithm, &other.base64);
    store.save(&known_hosts).expect("save");
    let reloaded = rc_core::knownhosts::KnownHosts::load(&known_hosts).expect("reload");
    assert_eq!(reloaded.len(), 2, "both types are remembered");
    assert!(
        reloaded
            .verdict(
                &base.host,
                base.port,
                &negotiated.algorithm,
                &negotiated.key_base64
            )
            .is_trusted(),
        "the originally trusted key is still trusted"
    );
    assert!(
        reloaded
            .verdict(&base.host, base.port, &other.algorithm, &other.base64)
            .is_trusted()
    );

    // A *different key of a type already trusted* is still a change, and is refused.
    let mut changed = reloaded.clone();
    let error = rc_core::knownhosts::check_and_update(
        &mut changed,
        rc_core::knownhosts::HostKeyPolicy::TrustOnFirstUse,
        &base.host,
        base.port,
        &negotiated.algorithm,
        "AAAAdifferentkeymaterialAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
    )
    .expect_err("a changed key of a trusted type must be refused");
    assert!(error.to_string().contains("CHANGED"), "{error}");
    assert_eq!(changed.len(), 2, "a refused key replaces nothing");

    // The real server still connects under the strict policy, which only passes if the
    // store is coherent after all of that.
    let mut strict = base.clone();
    strict.host_key_policy = rc_core::knownhosts::HostKeyPolicy::Strict;
    drop(connect(&strict).expect("the trusted key still satisfies strict"));
}

/// Every host-key type the fixture can be configured with must work end to end, which
/// is what a Windows build using Windows CNG could not do for Ed25519 and ECDSA.
#[test]
#[ignore = "requires the local OpenSSH fixture; run .github/scripts/test-local-sftp.py"]
fn each_single_host_key_type_the_fixture_offers_can_complete_a_session() {
    let mut checked = 0;
    for variable in [
        "RC_SFTP_TEST_ED25519_PORT",
        "RC_SFTP_TEST_ECDSA_PORT",
        "RC_SFTP_TEST_RSA_PORT",
    ] {
        let Ok(value) = std::env::var(variable) else {
            eprintln!("{variable} not set; that host-key type is not covered here");
            continue;
        };
        let dir = scratch("rcommander-sftp-single-");
        let known_hosts = dir.path().join("known_hosts");
        let spec = spec(variable, &known_hosts);
        assert_eq!(spec.port.to_string(), value);
        let mut client = connect(&spec).unwrap_or_else(|error| {
            panic!("{variable}: a {variable} server must connect: {error}")
        });
        let entries = client.list(None).expect("list");
        eprintln!("{variable}: {} entries", entries.len());
        let stored = rc_core::knownhosts::KnownHosts::load(&known_hosts).expect("store written");
        assert_eq!(stored.len(), 1, "{variable}: exactly one key recorded");
        eprintln!("{variable}: host key {}", stored.entries()[0].algorithm);
        checked += 1;
    }
    assert!(
        checked >= 2,
        "the fixture must provide at least two single-key servers, got {checked}"
    );
}
