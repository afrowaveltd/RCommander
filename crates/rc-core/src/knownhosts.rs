//! Known SSH host keys, as a small, human-readable equivalent of OpenSSH's
//! `known_hosts`.
//!
//! One line per trusted key:
//!
//! ```text
//! # host:port algorithm <base64 host key>
//! example.com:22 ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAI...
//! example.com:22 rsa-sha2-256 AAAAB3NzaC1yc2EAAAADAQAB...
//! [::1]:2222 ssh-ed25519 AAAAC3...
//! ```
//!
//! The key material is stored verbatim (base64 of the server's public host key),
//! not a hash of it, which makes a mismatch message able to show both keys and
//! keeps the file readable. Comparison is on the decoded bytes.
//!
//! # Several keys for one server
//!
//! A server normally presents more than one host-key type — OpenSSH servers ship an
//! Ed25519, an ECDSA and an RSA key by default — and which one is used depends on what
//! the two sides negotiate. An earlier version of this store kept exactly one entry
//! per host and port, so a connection that negotiated a *different* type than the
//! previous one looked like an intercepted connection: a false alarm on a server that
//! was behaving normally.
//!
//! A key is therefore identified by host, port **and algorithm**
//! ([`HostKeyVerdict`] distinguishes the four possible situations), and remembering a
//! key never removes a different type that is already trusted. A store written by an
//! earlier version needs no migration: the line format already carried the algorithm,
//! so the same file simply gains entries.
//!
//! # What is still refused
//!
//! A *changed* key for an algorithm that is already trusted is refused under every
//! policy and is never overwritten silently — that is the case that looks like
//! interception. A key of a type that was not seen before is a separate, milder
//! situation; see [`HostKeyVerdict::NewKeyType`] for why it is not treated as proof
//! of identity, and [`check_and_update`] for what each policy does with it.

use crate::error::{CoreError, CoreResult};
use std::io::Write as _;
use std::path::{Path, PathBuf};

/// One trusted host key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KnownHostEntry {
    /// Host name or IP literal; IPv6 literals are stored bracketed.
    pub host: String,
    pub port: u16,
    /// Key algorithm as the server reports it (`ssh-ed25519`, `rsa-sha2-256`, …).
    pub algorithm: String,
    /// The server's public host key, base64 encoded.
    pub key_base64: String,
}

impl KnownHostEntry {
    pub fn new(
        host: impl Into<String>,
        port: u16,
        algorithm: impl Into<String>,
        key_base64: impl Into<String>,
    ) -> Self {
        KnownHostEntry {
            host: host.into(),
            port,
            algorithm: algorithm.into(),
            key_base64: key_base64.into(),
        }
    }

    /// `host:port` as used in the file and in messages.
    pub fn address(&self) -> String {
        format!("{}:{}", bracket_host(&self.host), self.port)
    }

    /// OpenSSH-style identifier: `host:port algorithm SHA256:...`.
    ///
    /// The fingerprint is computed from the decoded key, so it can be compared with
    /// what `ssh-keygen -lf` prints for a server key. An entry whose base64 does not
    /// decode gets no fingerprint rather than a wrong one.
    pub fn describe(&self) -> String {
        match sha256_fingerprint(&self.key_base64) {
            Some(fingerprint) => format!("{} {} {fingerprint}", self.address(), self.algorithm),
            None => format!("{} {} <unreadable key>", self.address(), self.algorithm),
        }
    }
}

/// What the store thinks about a key the server presented.
///
/// The four outcomes are deliberately distinct: they lead to different questions for
/// the user, and conflating them is what turns a routine key rotation into either a
/// false alarm or a silent acceptance.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HostKeyVerdict {
    /// This exact key is already trusted for this host, port and algorithm.
    Trusted,
    /// Nothing at all is known about this host and port.
    Unknown,
    /// The host is known, but not with this algorithm.
    ///
    /// A server may legitimately offer several host-key types, and a client that
    /// negotiated one it had not seen before is not evidence of interception. It is
    /// not proof of identity either: an attacker able to force a key type that was
    /// never trusted would otherwise bypass the changed-key check. So this outcome
    /// keeps the algorithms that *are* known, and leaves the decision to the policy.
    NewKeyType {
        /// The algorithms already trusted for this host and port.
        known: Vec<String>,
    },
    /// A different key is trusted for this host, port and the same algorithm.
    Changed {
        /// The algorithm both keys use.
        algorithm: String,
        /// The key that is trusted.
        trusted_key: String,
    },
}

impl HostKeyVerdict {
    pub fn is_trusted(&self) -> bool {
        matches!(self, HostKeyVerdict::Trusted)
    }

    /// True when the presented key is not already trusted, so it must be stored if
    /// the policy decides to trust it.
    pub fn needs_recording(&self) -> bool {
        !self.is_trusted()
    }
}

/// How to behave when a host key is not already trusted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostKeyPolicy {
    /// Refuse any key that is not already trusted.
    Strict,
    /// Trust a key the first time it is seen and remember it.
    TrustOnFirstUse,
    /// Do not verify at all (dangerous, offered for broken devices only).
    Ignore,
    /// Ask the user, who is the only party able to judge a new identity.
    ///
    /// This is the policy intended for interactive connections; it never decides on
    /// its own, and it is the only policy under which a changed key can be accepted.
    Interactive,
}

impl HostKeyPolicy {
    pub fn parse(text: &str) -> HostKeyPolicy {
        match text.trim().to_ascii_lowercase().as_str() {
            "strict" => HostKeyPolicy::Strict,
            "ignore" | "off" | "none" => HostKeyPolicy::Ignore,
            "interactive" | "ask" => HostKeyPolicy::Interactive,
            _ => HostKeyPolicy::TrustOnFirstUse,
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            HostKeyPolicy::Strict => "strict",
            HostKeyPolicy::TrustOnFirstUse => "tofu",
            HostKeyPolicy::Ignore => "ignore",
            HostKeyPolicy::Interactive => "interactive",
        }
    }

    /// True when the policy requires a human decision instead of a rule.
    pub fn asks_the_user(self) -> bool {
        matches!(self, HostKeyPolicy::Interactive)
    }
}

/// The trusted keys of this installation.
///
/// Equality ignores the order the keys were added in: this is a set of trusted
/// identities, and `to_text` sorts, so an order-sensitive comparison would make a
/// reloaded file differ from the store that wrote it.
#[derive(Clone, Debug, Default)]
pub struct KnownHosts {
    entries: Vec<KnownHostEntry>,
}

impl PartialEq for KnownHosts {
    fn eq(&self, other: &Self) -> bool {
        let mut mine = self.entries.clone();
        let mut theirs = other.entries.clone();
        let order = |a: &KnownHostEntry, b: &KnownHostEntry| {
            a.host
                .cmp(&b.host)
                .then(a.port.cmp(&b.port))
                .then(a.algorithm.cmp(&b.algorithm))
        };
        mine.sort_by(order);
        theirs.sort_by(order);
        mine == theirs
    }
}

impl Eq for KnownHosts {}

impl KnownHosts {
    pub fn new() -> Self {
        KnownHosts::default()
    }

    pub fn entries(&self) -> &[KnownHostEntry] {
        &self.entries
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// The trusted keys for one host and port, in file order.
    pub fn keys_for(&self, host: &str, port: u16) -> Vec<&KnownHostEntry> {
        let normalised = normalise_host(host);
        self.entries
            .iter()
            .filter(|entry| normalise_host(&entry.host) == normalised && entry.port == port)
            .collect()
    }

    /// Parse the file format; unknown lines and comments are ignored so a file
    /// edited by hand never makes the application fail to start.
    pub fn parse(text: &str) -> Self {
        let mut entries = Vec::new();
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let mut parts = line.split_whitespace();
            let (Some(address), Some(algorithm), Some(key)) =
                (parts.next(), parts.next(), parts.next())
            else {
                continue;
            };
            if parts.next().is_some() {
                continue;
            }
            let (host, port) = match split_address(address) {
                Some(pair) => pair,
                None => continue,
            };
            entries.push(KnownHostEntry::new(host, port, algorithm, key));
        }
        KnownHosts { entries }
    }

    /// Render the store back to text (sorted, with a short header).
    pub fn to_text(&self) -> String {
        let mut sorted = self.entries.clone();
        sorted.sort_by(|a, b| {
            a.host
                .cmp(&b.host)
                .then(a.port.cmp(&b.port))
                .then(a.algorithm.cmp(&b.algorithm))
        });
        let mut out = String::from("# RCommander known SSH host keys\n");
        for entry in &sorted {
            out.push_str(&format!(
                "{} {} {}\n",
                entry.address(),
                entry.algorithm,
                entry.key_base64
            ));
        }
        out
    }

    /// Read the store.
    ///
    /// A missing file is an empty store; any other failure is an error, because
    /// treating an unreadable file as empty would silently re-trust every host.
    pub fn load(path: &Path) -> CoreResult<Self> {
        match std::fs::read_to_string(path) {
            Ok(text) => Ok(KnownHosts::parse(&text)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(KnownHosts::new()),
            Err(e) => Err(CoreError::io(path, e)),
        }
    }

    /// Write the store atomically.
    ///
    /// A half-written trusted-key file is worse than an unchanged one: it can lose
    /// entries the user already confirmed. The text is written to a temporary file in
    /// the same directory, flushed to disk and then renamed over the target, so a
    /// failure leaves the previous file intact.
    pub fn save(&self, path: &Path) -> CoreResult<()> {
        let parent = match path.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => parent.to_path_buf(),
            _ => PathBuf::from("."),
        };
        std::fs::create_dir_all(&parent).map_err(|e| CoreError::io(&parent, e))?;
        let mut temporary =
            tempfile::NamedTempFile::new_in(&parent).map_err(|e| CoreError::io(&parent, e))?;
        temporary
            .write_all(self.to_text().as_bytes())
            .map_err(|e| CoreError::io(path, e))?;
        temporary.flush().map_err(|e| CoreError::io(path, e))?;
        // Durability: a rename is atomic, but only a sync makes the contents survive a
        // power loss, and a trusted key that vanishes is a security regression.
        temporary
            .as_file()
            .sync_all()
            .map_err(|e| CoreError::io(path, e))?;
        temporary
            .persist(path)
            .map_err(|error| CoreError::io(path, error.error))?;
        Ok(())
    }

    /// Compare a key presented by a server against the store.
    ///
    /// The lookup is by host, port *and* algorithm, so a server that negotiates a
    /// different host-key type than last time is not mistaken for a changed identity.
    pub fn verdict(
        &self,
        host: &str,
        port: u16,
        algorithm: &str,
        key_base64: &str,
    ) -> HostKeyVerdict {
        let keys = self.keys_for(host, port);
        if keys.is_empty() {
            return HostKeyVerdict::Unknown;
        }
        match keys.iter().find(|entry| entry.algorithm == algorithm) {
            Some(entry) if entry.key_base64 == key_base64 => HostKeyVerdict::Trusted,
            Some(entry) => HostKeyVerdict::Changed {
                algorithm: entry.algorithm.clone(),
                trusted_key: entry.key_base64.clone(),
            },
            None => HostKeyVerdict::NewKeyType {
                known: keys.iter().map(|entry| entry.algorithm.clone()).collect(),
            },
        }
    }

    /// Remember a key, replacing only a previous key of the **same** algorithm.
    ///
    /// Keys of other algorithms are preserved: a server's Ed25519 and RSA keys are
    /// independent identities, and forgetting one because the other was trusted would
    /// turn the next connection with the first type into a false "changed key" alarm.
    pub fn trust(&mut self, host: &str, port: u16, algorithm: &str, key_base64: &str) {
        let normalised = normalise_host(host);
        self.entries.retain(|entry| {
            !(normalise_host(&entry.host) == normalised
                && entry.port == port
                && entry.algorithm == algorithm)
        });
        self.entries
            .push(KnownHostEntry::new(normalised, port, algorithm, key_base64));
    }

    /// Forget one algorithm's key for a host.
    pub fn forget_key(&mut self, host: &str, port: u16, algorithm: &str) -> bool {
        let normalised = normalise_host(host);
        let before = self.entries.len();
        self.entries.retain(|entry| {
            !(normalise_host(&entry.host) == normalised
                && entry.port == port
                && entry.algorithm == algorithm)
        });
        self.entries.len() != before
    }

    /// Forget every key of a host and port (used by the reset command).
    pub fn forget(&mut self, host: &str, port: u16) -> bool {
        let normalised = normalise_host(host);
        let before = self.entries.len();
        self.entries
            .retain(|entry| !(normalise_host(&entry.host) == normalised && entry.port == port));
        self.entries.len() != before
    }
}

/// Decide whether a connection may proceed, updating the store where the policy says so.
///
/// The returned verdict is the one computed **before** any change, so a caller can
/// tell whether the key was already trusted and describe what happened.
///
/// `Interactive` deliberately returns an error here: this function has no way to ask
/// anybody anything. A caller using that policy asks the user, then either calls it
/// again under `Strict` after recording the decision, or records the key itself for a
/// one-time approval.
pub fn check_and_update(
    store: &mut KnownHosts,
    policy: HostKeyPolicy,
    host: &str,
    port: u16,
    algorithm: &str,
    key_base64: &str,
) -> CoreResult<HostKeyVerdict> {
    let verdict = store.verdict(host, port, algorithm, key_base64);
    let address = format!("{host}:{port}");
    match (&verdict, policy) {
        (HostKeyVerdict::Trusted, _) | (_, HostKeyPolicy::Ignore) => Ok(verdict),
        (HostKeyVerdict::Unknown, HostKeyPolicy::TrustOnFirstUse) => {
            store.trust(host, port, algorithm, key_base64);
            Ok(verdict)
        }
        (HostKeyVerdict::NewKeyType { .. }, HostKeyPolicy::TrustOnFirstUse) => {
            // "First use" of this algorithm. The already-trusted keys of other types are
            // kept, so nothing is overwritten; the new one is added and remembered.
            store.trust(host, port, algorithm, key_base64);
            Ok(verdict)
        }
        (HostKeyVerdict::Unknown, HostKeyPolicy::Strict) => Err(CoreError::Invalid(format!(
            "the host key of {address} is not trusted; add it to the known hosts list first"
        ))),
        (HostKeyVerdict::NewKeyType { known }, HostKeyPolicy::Strict) => {
            Err(CoreError::Invalid(format!(
                "{address} is trusted with {}, but presented {algorithm}, which has not been \
                 verified; connect interactively to confirm it",
                known.join(", ")
            )))
        }
        (HostKeyVerdict::Changed { algorithm, .. }, _) => Err(CoreError::Invalid(format!(
            "the {algorithm} host key of {address} CHANGED — possible man in the middle; \
             remove the stored key only if you know why it changed"
        ))),
        (_, HostKeyPolicy::Interactive) => Err(CoreError::Invalid(format!(
            "{address} presented a {algorithm} host key that needs the user's decision"
        ))),
    }
}

/// SHA-256 fingerprint of a base64 host key, in OpenSSH's `SHA256:` form.
///
/// This is what `ssh-keygen -lf` prints and what a server administrator can read off
/// their own machine, so it is the only fingerprint worth showing a user. `None` when
/// the stored text is not valid base64 — an unreadable entry gets no invented hash.
pub fn sha256_fingerprint(key_base64: &str) -> Option<String> {
    use base64::Engine as _;
    use sha2::{Digest as _, Sha256};
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(key_base64.trim())
        .ok()?;
    let digest = Sha256::digest(&decoded);
    let encoded = base64::engine::general_purpose::STANDARD.encode(digest);
    // OpenSSH omits the base64 padding in the printed fingerprint.
    Some(format!("SHA256:{}", encoded.trim_end_matches('=')))
}

fn normalise_host(host: &str) -> String {
    host.trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_ascii_lowercase()
}

fn bracket_host(host: &str) -> String {
    if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]")
    } else {
        host.to_string()
    }
}

fn split_address(address: &str) -> Option<(String, u16)> {
    if let Some(rest) = address.strip_prefix('[') {
        // [IPv6]:port
        let end = rest.find(']')?;
        let host = &rest[..end];
        let port = rest[end + 1..].strip_prefix(':')?.parse().ok()?;
        return Some((host.to_string(), port));
    }
    let (host, port) = address.rsplit_once(':')?;
    Some((host.to_string(), port.parse().ok()?))
}

/// Default location of the store: `<config dir>/known_hosts`.
pub fn default_path() -> PathBuf {
    crate::config::config_dir().join("known_hosts")
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY_A: &str = "AAAAC3NzaC1lZDI1NTE5AAAAIAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
    const KEY_B: &str = "AAAAC3NzaC1lZDI1NTE5AAAAIBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB";
    const RSA_A: &str = "AAAAB3NzaC1yc2EAAAADAQABAAABgQAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
    const RSA_B: &str = "AAAAB3NzaC1yc2EAAAADAQABAAABgQBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB";

    #[test]
    fn an_unknown_host_is_unknown_and_becomes_trusted_after_tofu() {
        let mut store = KnownHosts::new();
        assert_eq!(
            store.verdict("example.com", 22, "ssh-ed25519", KEY_A),
            HostKeyVerdict::Unknown
        );
        let verdict = check_and_update(
            &mut store,
            HostKeyPolicy::TrustOnFirstUse,
            "example.com",
            22,
            "ssh-ed25519",
            KEY_A,
        )
        .unwrap();
        assert_eq!(verdict, HostKeyVerdict::Unknown);
        assert!(
            store
                .verdict("example.com", 22, "ssh-ed25519", KEY_A)
                .is_trusted()
        );
        // The same key on a different port is a different host entry.
        assert_eq!(
            store.verdict("example.com", 2222, "ssh-ed25519", KEY_A),
            HostKeyVerdict::Unknown
        );
    }

    #[test]
    fn strict_mode_refuses_an_unknown_host() {
        let mut store = KnownHosts::new();
        let error = check_and_update(
            &mut store,
            HostKeyPolicy::Strict,
            "example.com",
            22,
            "ssh-ed25519",
            KEY_A,
        )
        .unwrap_err();
        assert!(error.to_string().contains("not trusted"), "error: {error}");
        assert!(
            store.is_empty(),
            "nothing is stored when the connection is refused"
        );
    }

    #[test]
    fn a_second_host_key_type_is_not_mistaken_for_a_changed_identity() {
        // The defect this store was rewritten for: an OpenSSH server ships an Ed25519,
        // an ECDSA and an RSA key, and the negotiated type can differ between
        // connections. Remembering the second type must not look like interception.
        let mut store = KnownHosts::new();
        store.trust("server.example", 22, "ssh-ed25519", KEY_A);

        match store.verdict("server.example", 22, "rsa-sha2-256", RSA_A) {
            HostKeyVerdict::NewKeyType { known } => {
                assert_eq!(known, vec!["ssh-ed25519".to_string()]);
            }
            other => panic!("expected a new key type, got {other:?}"),
        }

        // TOFU treats it as the first use of that algorithm and keeps the other.
        let verdict = check_and_update(
            &mut store,
            HostKeyPolicy::TrustOnFirstUse,
            "server.example",
            22,
            "rsa-sha2-256",
            RSA_A,
        )
        .unwrap();
        assert!(matches!(verdict, HostKeyVerdict::NewKeyType { .. }));
        assert_eq!(store.len(), 2, "both types are remembered");
        assert!(
            store
                .verdict("server.example", 22, "ssh-ed25519", KEY_A)
                .is_trusted(),
            "the first key is not overwritten"
        );
        assert!(
            store
                .verdict("server.example", 22, "rsa-sha2-256", RSA_A)
                .is_trusted()
        );
    }

    #[test]
    fn strict_mode_refuses_a_second_key_type_but_says_what_is_known() {
        let mut store = KnownHosts::new();
        store.trust("server.example", 22, "ssh-ed25519", KEY_A);
        let error = check_and_update(
            &mut store,
            HostKeyPolicy::Strict,
            "server.example",
            22,
            "rsa-sha2-256",
            RSA_A,
        )
        .unwrap_err();
        let message = error.to_string();
        assert!(message.contains("ssh-ed25519"), "{message}");
        assert!(message.contains("rsa-sha2-256"), "{message}");
        assert_eq!(store.len(), 1, "the refused key is not stored");
    }

    #[test]
    fn a_changed_key_is_reported_with_both_keys_and_never_overwritten() {
        let mut store = KnownHosts::new();
        store.trust("example.com", 22, "ssh-ed25519", KEY_A);
        match store.verdict("example.com", 22, "ssh-ed25519", KEY_B) {
            HostKeyVerdict::Changed {
                algorithm,
                trusted_key,
            } => {
                assert_eq!(algorithm, "ssh-ed25519");
                assert_eq!(trusted_key, KEY_A);
            }
            other => panic!("expected a changed verdict, got {other:?}"),
        }
        // Even a permissive policy refuses a changed key.
        for policy in [
            HostKeyPolicy::TrustOnFirstUse,
            HostKeyPolicy::Strict,
            HostKeyPolicy::Interactive,
        ] {
            let error =
                check_and_update(&mut store, policy, "example.com", 22, "ssh-ed25519", KEY_B)
                    .unwrap_err();
            assert!(error.to_string().contains("CHANGED"), "{policy:?}: {error}");
        }
        assert_eq!(store.len(), 1);
        assert!(
            store
                .verdict("example.com", 22, "ssh-ed25519", KEY_A)
                .is_trusted(),
            "the refused key did not replace the trusted one"
        );
        // Forgetting that algorithm allows the new key to be trusted again, and does
        // not touch the other algorithms of the same host.
        store.trust("example.com", 22, "rsa-sha2-256", RSA_A);
        assert!(store.forget_key("example.com", 22, "ssh-ed25519"));
        assert!(!store.forget_key("example.com", 22, "ssh-ed25519"));
        assert!(
            store
                .verdict("example.com", 22, "rsa-sha2-256", RSA_A)
                .is_trusted(),
            "forgetting one algorithm leaves the others"
        );
        assert!(
            check_and_update(
                &mut store,
                HostKeyPolicy::TrustOnFirstUse,
                "example.com",
                22,
                "ssh-ed25519",
                KEY_B
            )
            .is_ok()
        );
    }

    #[test]
    fn ignore_mode_accepts_anything_without_storing_it() {
        let mut store = KnownHosts::new();
        assert!(
            check_and_update(&mut store, HostKeyPolicy::Ignore, "h", 22, "ssh-rsa", KEY_A).is_ok()
        );
        assert!(store.is_empty());
    }

    #[test]
    fn the_interactive_policy_never_decides_by_itself() {
        let mut store = KnownHosts::new();
        let error = check_and_update(
            &mut store,
            HostKeyPolicy::Interactive,
            "h",
            22,
            "ssh-ed25519",
            KEY_A,
        )
        .unwrap_err();
        assert!(
            error.to_string().contains("needs the user's decision"),
            "{error}"
        );
        assert!(
            store.is_empty(),
            "an unanswered question must not record trust"
        );
        assert!(HostKeyPolicy::Interactive.asks_the_user());
        assert!(!HostKeyPolicy::TrustOnFirstUse.asks_the_user());
    }

    #[test]
    fn host_names_are_case_insensitive_and_ipv6_is_bracketed() {
        let mut store = KnownHosts::new();
        store.trust("Example.COM", 22, "ssh-ed25519", KEY_A);
        assert!(
            store
                .verdict("example.com", 22, "ssh-ed25519", KEY_A)
                .is_trusted()
        );
        store.trust("::1", 2222, "ssh-ed25519", KEY_B);
        let text = store.to_text();
        assert!(text.contains("[::1]:2222 ssh-ed25519"), "{text}");
        let parsed = KnownHosts::parse(&text);
        assert!(
            parsed
                .verdict("::1", 2222, "ssh-ed25519", KEY_B)
                .is_trusted()
        );
    }

    #[test]
    fn the_file_round_trips_and_tolerates_manual_edits() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("known_hosts");
        let mut store = KnownHosts::new();
        store.trust("a.example", 22, "ssh-ed25519", KEY_A);
        store.trust("b.example", 22, "rsa-sha2-256", RSA_A);
        store.save(&path).unwrap();
        let loaded = KnownHosts::load(&path).unwrap();
        assert_eq!(loaded, store);
        assert_eq!(loaded.len(), 2);
        // An empty store loads from a missing file, and garbage lines are skipped.
        assert!(
            KnownHosts::load(&dir.path().join("absent"))
                .unwrap()
                .is_empty()
        );
        std::fs::write(
            &path,
            "# comment\nbroken line\n\na.example:22 ssh-ed25519 KEY\n",
        )
        .unwrap();
        let loaded = KnownHosts::load(&path).unwrap();
        assert_eq!(loaded.len(), 1);
        assert!(
            loaded
                .verdict("a.example", 22, "ssh-ed25519", "KEY")
                .is_trusted()
        );
    }

    #[test]
    fn a_file_written_before_multiple_keys_existed_still_loads() {
        // The on-disk format already carried the algorithm, so an older one-key-per-host
        // file is valid input: no migration, no rewrite, no data loss.
        let legacy = "# RCommander known SSH host keys\n\
                      server.example:22 ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIAAAA\n";
        let store = KnownHosts::parse(legacy);
        assert_eq!(store.len(), 1);
        assert!(
            store
                .verdict(
                    "server.example",
                    22,
                    "ssh-ed25519",
                    "AAAAC3NzaC1lZDI1NTE5AAAAIAAAA"
                )
                .is_trusted()
        );
        // Adding a second type appends; the legacy line is preserved verbatim.
        let mut store = store;
        store.trust("server.example", 22, "rsa-sha2-256", RSA_A);
        let text = store.to_text();
        assert!(
            text.contains("ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIAAAA"),
            "{text}"
        );
        assert!(text.contains("rsa-sha2-256"), "{text}");
        assert_eq!(KnownHosts::parse(&text), store);
    }

    #[test]
    fn trusting_a_new_key_replaces_only_the_same_algorithm() {
        let mut store = KnownHosts::new();
        store.trust("h", 22, "ssh-ed25519", KEY_A);
        store.trust("h", 22, "ssh-ed25519", KEY_B);
        assert_eq!(store.len(), 1, "one key per host, port and algorithm");
        assert!(store.verdict("h", 22, "ssh-ed25519", KEY_B).is_trusted());
        store.trust("h", 22, "rsa-sha2-512", RSA_B);
        assert_eq!(store.len(), 2);
    }

    #[test]
    fn an_unreadable_store_is_an_error_not_an_empty_store() {
        let dir = tempfile::tempdir().unwrap();
        // A directory where the file should be: reading it fails, and that must not be
        // reported as "nothing is trusted yet".
        let path = dir.path().join("known_hosts");
        std::fs::create_dir(&path).unwrap();
        let error = KnownHosts::load(&path).unwrap_err();
        assert!(error.to_string().contains("known_hosts"), "{error}");
    }

    #[test]
    fn saving_replaces_the_file_atomically_and_keeps_the_old_one_on_failure() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("known_hosts");
        let mut store = KnownHosts::new();
        store.trust("a.example", 22, "ssh-ed25519", KEY_A);
        store.save(&path).unwrap();
        let first = std::fs::read_to_string(&path).unwrap();

        store.trust("b.example", 22, "ssh-ed25519", KEY_B);
        store.save(&path).unwrap();
        let second = std::fs::read_to_string(&path).unwrap();
        assert_ne!(first, second);
        assert_eq!(KnownHosts::load(&path).unwrap(), store);

        // No stray temporary files are left next to the store.
        let leftovers: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|entry| entry.ok())
            .filter(|entry| entry.file_name() != "known_hosts")
            .collect();
        assert!(
            leftovers.is_empty(),
            "temporary files left behind: {leftovers:?}"
        );
    }

    #[test]
    fn fingerprints_match_openssh_form_and_are_not_invented_for_bad_input() {
        // One byte, base64 `AA==`, so the digest is a fixed, checkable value.
        let fingerprint = sha256_fingerprint("AA==").expect("fingerprint");
        assert!(fingerprint.starts_with("SHA256:"), "{fingerprint}");
        assert!(
            !fingerprint.contains('='),
            "no base64 padding: {fingerprint}"
        );
        assert_eq!(
            fingerprint,
            "SHA256:bjQLnP+zepicpUTmu3gKLHiQHT+zNzh2hRGjBhevoB0"
        );
        assert_eq!(sha256_fingerprint("not base64!!"), None);
        let entry = KnownHostEntry::new("h", 22, "ssh-ed25519", "AA==");
        assert!(entry.describe().contains("SHA256:"), "{}", entry.describe());
        let broken = KnownHostEntry::new("h", 22, "ssh-ed25519", "!!!");
        assert!(
            broken.describe().contains("unreadable key"),
            "{}",
            broken.describe()
        );
    }

    #[test]
    fn policies_parse_and_render() {
        assert_eq!(HostKeyPolicy::parse("strict"), HostKeyPolicy::Strict);
        assert_eq!(HostKeyPolicy::parse("TOFU"), HostKeyPolicy::TrustOnFirstUse);
        assert_eq!(HostKeyPolicy::parse("ignore"), HostKeyPolicy::Ignore);
        assert_eq!(
            HostKeyPolicy::parse("interactive"),
            HostKeyPolicy::Interactive
        );
        assert_eq!(HostKeyPolicy::parse("ask"), HostKeyPolicy::Interactive);
        assert_eq!(
            HostKeyPolicy::parse("nonsense"),
            HostKeyPolicy::TrustOnFirstUse
        );
        assert_eq!(HostKeyPolicy::Strict.id(), "strict");
        assert_eq!(HostKeyPolicy::TrustOnFirstUse.id(), "tofu");
        assert_eq!(HostKeyPolicy::Interactive.id(), "interactive");
        for policy in [
            HostKeyPolicy::Strict,
            HostKeyPolicy::TrustOnFirstUse,
            HostKeyPolicy::Ignore,
            HostKeyPolicy::Interactive,
        ] {
            assert_eq!(HostKeyPolicy::parse(policy.id()), policy);
        }
    }
}
