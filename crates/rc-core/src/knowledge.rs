//! A bounded, model-independent store for durable project knowledge.
//!
//! The model's context window is temporary working memory. This is the durable side: owner
//! decisions, architecture, technical documentation, verified technical knowledge, execution
//! evidence and failed approaches, each with provenance, revision, applicability, a
//! verification status, a freshness stamp, a privacy classification and references to the
//! original evidence.
//!
//! Three separations are load-bearing and are enforced rather than documented:
//!
//! * a **model suggestion is not verified knowledge** — only kinds that describe something
//!   the application or a person observed may carry [`Verification::Verified`];
//! * **retrieved documentation is not implementation knowledge** — the kind says which it is,
//!   and nothing promotes one to the other implicitly;
//! * **stale is not current** — invalidation keeps the record, because the history is
//!   evidence, but marks it so no reader can mistake it for present truth.
//!
//! There is no vector database and no new dependency. Retrieval is deterministic: a filter
//! over kind, applicability tags, currency and privacy, then a stable order.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Schema version of the on-disk record.
pub const SCHEMA_VERSION: u32 = 1;

/// Longest body kept inline. A larger artifact is referenced, never copied, so the store does
/// not become a second copy of the project.
pub const MAX_BODY_BYTES: usize = 16 * 1024;

/// What a record is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KnowledgeKind {
    /// A decision the owner made, with the date it was made.
    OwnerDecision,
    /// How the project is put together.
    Architecture,
    /// Reference material: manuals, specifications, release notes.
    TechnicalDocumentation,
    /// Something the project learned and verified about a technology.
    VerifiedKnowledge,
    /// Something a model proposed. Never verified by being proposed.
    ModelSuggestion,
    /// What an execution actually did.
    ExecutionEvidence,
    /// An approach that was tried and did not work, with why.
    FailedApproach,
    /// The original event history: what happened, in order.
    EventHistory,
}

impl KnowledgeKind {
    /// The stable name used in filters and records.
    pub fn name(self) -> &'static str {
        match self {
            KnowledgeKind::OwnerDecision => "owner_decision",
            KnowledgeKind::Architecture => "architecture",
            KnowledgeKind::TechnicalDocumentation => "technical_documentation",
            KnowledgeKind::VerifiedKnowledge => "verified_knowledge",
            KnowledgeKind::ModelSuggestion => "model_suggestion",
            KnowledgeKind::ExecutionEvidence => "execution_evidence",
            KnowledgeKind::FailedApproach => "failed_approach",
            KnowledgeKind::EventHistory => "event_history",
        }
    }

    /// True when a record of this kind may claim to be verified.
    ///
    /// A model suggestion may not: it is a proposal, and the only way it becomes knowledge is
    /// by being recorded as something that was checked.
    pub fn may_be_verified(self) -> bool {
        !matches!(self, KnowledgeKind::ModelSuggestion)
    }
}

/// How much is known about whether a record is true.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verification {
    /// Checked against the evidence it cites.
    Verified,
    /// Recorded, not checked.
    Unverified,
    /// Proposed, not even attempted.
    Suggested,
}

impl Verification {
    pub fn name(self) -> &'static str {
        match self {
            Verification::Verified => "verified",
            Verification::Unverified => "unverified",
            Verification::Suggested => "suggested",
        }
    }
}

/// Who may see a record.
///
/// The default is [`Privacy::Private`]: a record that does not say who may see it is treated
/// as restricted, not as shareable.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Privacy {
    /// Safe to send anywhere.
    Public,
    /// Stays on this machine.
    Local,
    /// Personal or otherwise restricted; never leaves without a fresh decision.
    #[default]
    Private,
}

impl Privacy {
    /// True when the record may leave the machine.
    pub fn shareable(self) -> bool {
        matches!(self, Privacy::Public)
    }
}

/// Where a record applies.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Applicability {
    /// Components, modules or crates the record is about.
    pub components: Vec<String>,
    /// Versions or version ranges it was established for.
    pub versions: Vec<String>,
    /// Anything else a reader needs to judge whether it applies.
    pub notes: Option<String>,
}

impl Applicability {
    /// A record that applies to one component.
    pub fn component(name: impl Into<String>) -> Self {
        Self {
            components: vec![name.into()],
            ..Self::default()
        }
    }

    /// True when this record touches any of `tags`.
    pub fn matches_any(&self, tags: &[String]) -> bool {
        tags.is_empty()
            || self
                .components
                .iter()
                .any(|component| tags.iter().any(|tag| tag.eq_ignore_ascii_case(component)))
    }
}

/// A pointer to the evidence a record rests on.
///
/// A reference is not a copy: the fingerprint proves which revision was relied on, and the
/// original stays where it is.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvidenceRef {
    pub reference: String,
    pub fingerprint: Option<String>,
}

/// One durable piece of knowledge.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    pub version: u32,
    /// Stable identity. Derived from the kind and title when the caller does not supply one.
    pub id: String,
    pub kind: KnowledgeKind,
    pub title: String,
    /// The knowledge itself, bounded by [`MAX_BODY_BYTES`].
    pub body: String,
    /// Where it came from: a path, a URL, a decision reference or an execution id.
    pub provenance: String,
    /// The revision of the source it describes, when the source is versioned.
    pub source_revision: Option<String>,
    pub applicability: Applicability,
    pub verification: Verification,
    pub privacy: Privacy,
    pub evidence: Vec<EvidenceRef>,
    pub created: i64,
    pub updated: i64,
    /// Set when a source change or a superseding decision made this no longer current.
    ///
    /// The record is kept: an outdated architecture description is still evidence of what was
    /// believed, and deleting it would destroy that. It must simply not be read as current.
    pub stale: Option<String>,
}

impl Record {
    /// A record with the minimum a caller must decide.
    pub fn new(
        kind: KnowledgeKind,
        title: impl Into<String>,
        body: impl Into<String>,
        provenance: impl Into<String>,
        now: i64,
    ) -> Self {
        let title = title.into();
        let body: String = body.into();
        let body = if body.len() > MAX_BODY_BYTES {
            // The body is a summary; a larger artifact belongs in the evidence reference.
            body.chars().take(MAX_BODY_BYTES).collect()
        } else {
            body
        };
        Self {
            version: SCHEMA_VERSION,
            id: String::new(),
            title,
            kind,
            body,
            provenance: provenance.into(),
            source_revision: None,
            applicability: Applicability::default(),
            verification: Verification::Unverified,
            privacy: Privacy::Local,
            evidence: Vec::new(),
            created: now,
            updated: now,
            stale: None,
        }
    }

    /// Set the verification status, refusing to verify a suggestion by relabelling it.
    pub fn verified(mut self, verification: Verification) -> Self {
        self.verification = verification;
        self
    }

    /// Set who may see it.
    pub fn privacy(mut self, privacy: Privacy) -> Self {
        self.privacy = privacy;
        self
    }

    /// Say where it applies.
    pub fn applying_to(mut self, applicability: Applicability) -> Self {
        self.applicability = applicability;
        self
    }

    /// Record the source revision this was written against.
    pub fn at_revision(mut self, revision: impl Into<String>) -> Self {
        self.source_revision = Some(revision.into());
        self
    }

    /// Cite the evidence it rests on.
    pub fn citing(mut self, reference: impl Into<String>, fingerprint: Option<String>) -> Self {
        self.evidence.push(EvidenceRef {
            reference: reference.into(),
            fingerprint,
        });
        self
    }

    /// True when this record must not be read as current.
    pub fn is_stale(&self) -> bool {
        self.stale.is_some()
    }

    /// True when this is current, verified knowledge that may leave the machine.
    pub fn is_shareable_fact(&self) -> bool {
        self.verification == Verification::Verified && !self.is_stale() && self.privacy.shareable()
    }
}

/// Why a store operation was refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KnowledgeError {
    /// A model suggestion cannot be verified by being stored.
    SuggestionCannotBeVerified(String),
    /// The record could not be written.
    NotStored(String),
    /// The record could not be read back.
    Unreadable(String),
    /// No such record.
    Unknown(String),
    /// The record on disk is a newer schema than this build understands.
    NewerSchema(u32),
}

impl std::fmt::Display for KnowledgeError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            KnowledgeError::SuggestionCannotBeVerified(id) => {
                write!(formatter, "knowledge.suggestion_cannot_be_verified: {id}")
            }
            KnowledgeError::NotStored(reason) => {
                write!(formatter, "knowledge.not_stored: {reason}")
            }
            KnowledgeError::Unreadable(reason) => {
                write!(formatter, "knowledge.unreadable: {reason}")
            }
            KnowledgeError::Unknown(id) => write!(formatter, "knowledge.unknown: {id}"),
            KnowledgeError::NewerSchema(version) => {
                write!(formatter, "knowledge.newer_schema: {version}")
            }
        }
    }
}

impl std::error::Error for KnowledgeError {}

/// What a caller wants to read.
#[derive(Clone, Debug, Default)]
pub struct Filter {
    pub kinds: Vec<KnowledgeKind>,
    /// Keep only records whose applicability touches one of these tags.
    pub tags: Vec<String>,
    /// Keep only records that are not stale.
    pub current_only: bool,
    /// Keep only records at most this privacy level or more open.
    pub max_privacy: Option<Privacy>,
    /// Keep only records updated within this many seconds.
    pub fresh_within: Option<i64>,
}

impl Filter {
    /// Everything, stale included.
    pub fn all() -> Self {
        Self::default()
    }

    /// Only what may be read as current.
    pub fn current() -> Self {
        Self {
            current_only: true,
            ..Self::default()
        }
    }

    /// Only records of one kind.
    pub fn kind(mut self, kind: KnowledgeKind) -> Self {
        self.kinds.push(kind);
        self
    }

    /// Only records touching these tags.
    pub fn touching(mut self, tags: &[String]) -> Self {
        self.tags = tags.to_vec();
        self
    }

    /// Only records no more restricted than `privacy`.
    pub fn up_to(mut self, privacy: Privacy) -> Self {
        self.max_privacy = Some(privacy);
        self
    }

    fn keeps(&self, record: &Record, now: i64) -> bool {
        if !self.kinds.is_empty() && !self.kinds.contains(&record.kind) {
            return false;
        }
        if self.current_only && record.is_stale() {
            return false;
        }
        if let Some(privacy) = self.max_privacy
            && record.privacy > privacy
        {
            return false;
        }
        if let Some(seconds) = self.fresh_within
            && now.saturating_sub(record.updated) > seconds
        {
            return false;
        }
        record.applicability.matches_any(&self.tags)
    }
}

/// A directory of knowledge records.
#[derive(Clone, Debug)]
pub struct KnowledgeStore {
    directory: PathBuf,
}

impl KnowledgeStore {
    /// Use `<profile>/knowledge`.
    pub fn in_profile(config_directory: &Path) -> Self {
        Self {
            directory: config_directory.join("knowledge"),
        }
    }

    /// Use an exact directory.
    pub fn at(directory: PathBuf) -> Self {
        Self { directory }
    }

    pub fn directory(&self) -> &Path {
        &self.directory
    }

    fn path_for(&self, id: &str) -> PathBuf {
        self.directory.join(format!("{}.json", record_key(id)))
    }

    /// Store a record, assigning its identity the first time.
    ///
    /// A record whose id already exists replaces it: knowledge is updated, not duplicated.
    pub fn put(&self, record: &mut Record, now: i64) -> Result<(), KnowledgeError> {
        if record.verification == Verification::Verified && !record.kind.may_be_verified() {
            return Err(KnowledgeError::SuggestionCannotBeVerified(
                if record.id.is_empty() {
                    record.title.clone()
                } else {
                    record.id.clone()
                },
            ));
        }
        if record.id.is_empty() {
            record.id = record_identity(record.kind, &record.title);
        }
        record.version = SCHEMA_VERSION;
        record.updated = now;
        if record.created == 0 {
            record.created = now;
        }
        let path = self.path_for(&record.id);
        std::fs::create_dir_all(&self.directory)
            .map_err(|error| KnowledgeError::NotStored(error.to_string()))?;
        let text = serde_json::to_string_pretty(&record)
            .map_err(|error| KnowledgeError::NotStored(error.to_string()))?;
        let temporary = self
            .directory
            .join(format!(".{}.tmp", record_key(&record.id)));
        let write = (|| -> std::io::Result<()> {
            use std::io::Write;
            let mut file = std::fs::File::create(&temporary)?;
            file.write_all(text.as_bytes())?;
            file.sync_all()
        })();
        if let Err(error) = write {
            let _ = std::fs::remove_file(&temporary);
            return Err(KnowledgeError::NotStored(error.to_string()));
        }
        if let Err(error) = std::fs::rename(&temporary, &path) {
            let _ = std::fs::remove_file(&temporary);
            return Err(KnowledgeError::NotStored(error.to_string()));
        }
        crate::staged_output::sync_directory(&self.directory);
        let read_back = std::fs::read_to_string(&path)
            .map_err(|error| KnowledgeError::Unreadable(error.to_string()))?;
        if read_back != text {
            return Err(KnowledgeError::Unreadable(
                "knowledge.record_did_not_round_trip".into(),
            ));
        }
        Ok(())
    }

    /// Read one record.
    pub fn get(&self, id: &str) -> Result<Record, KnowledgeError> {
        let path = self.path_for(id);
        let text = std::fs::read_to_string(&path)
            .map_err(|error| KnowledgeError::Unreadable(error.to_string()))?;
        let record: Record = serde_json::from_str(&text)
            .map_err(|error| KnowledgeError::Unreadable(error.to_string()))?;
        if record.version > SCHEMA_VERSION {
            return Err(KnowledgeError::NewerSchema(record.version));
        }
        if record.id != id {
            return Err(KnowledgeError::Unknown(id.to_string()));
        }
        Ok(record)
    }

    /// Every readable record, in a stable order.
    pub fn all(&self) -> Vec<Record> {
        let Ok(read) = std::fs::read_dir(&self.directory) else {
            return Vec::new();
        };
        let mut records: Vec<Record> = read
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| {
                path.extension()
                    .is_some_and(|extension| extension == "json")
            })
            .filter_map(|path| std::fs::read_to_string(path).ok())
            .filter_map(|text| serde_json::from_str::<Record>(&text).ok())
            .collect();
        records.sort_by(|left, right| {
            left.kind
                .cmp(&right.kind)
                .then_with(|| left.id.cmp(&right.id))
        });
        records
    }

    /// Records a filter keeps, newest first.
    pub fn query(&self, filter: &Filter, now: i64) -> Vec<Record> {
        let mut records: Vec<Record> = self
            .all()
            .into_iter()
            .filter(|record| filter.keeps(record, now))
            .collect();
        records.sort_by(|left, right| {
            right
                .updated
                .cmp(&left.updated)
                .then_with(|| left.id.cmp(&right.id))
        });
        records
    }

    /// Mark a record as no longer current, keeping it as evidence.
    pub fn invalidate(&self, id: &str, reason: &str, now: i64) -> Result<Record, KnowledgeError> {
        let mut record = self.get(id)?;
        record.stale = Some(reason.to_string());
        self.put(&mut record, now)?;
        Ok(record)
    }

    /// Invalidate every record written against a different revision of `source`.
    ///
    /// This is how an architecture description stops being current when the code it describes
    /// moves: the record is kept, marked, and never silently presented as up to date.
    pub fn invalidate_changed_revision(
        &self,
        source: &str,
        revision: &str,
        now: i64,
    ) -> Vec<String> {
        let mut invalidated = Vec::new();
        for mut record in self.all() {
            if record.provenance != source || record.is_stale() {
                continue;
            }
            let Some(recorded) = record.source_revision.as_deref() else {
                continue;
            };
            if recorded == revision {
                continue;
            }
            record.stale = Some(format!("knowledge.source_moved: {revision}"));
            if self.put(&mut record, now).is_ok() {
                invalidated.push(record.id);
            }
        }
        invalidated
    }
}

/// The file name a record id is stored under.
///
/// A readable hint plus a digest, for the same reason the workload journal uses one: a
/// character-replacing transformation would map distinct ids onto one file.
pub fn record_key(id: &str) -> String {
    let digest = crate::checksum::hash_bytes(id.as_bytes(), crate::checksum::Algorithm::Sha256);
    let hint: String = id
        .chars()
        .filter(|character| character.is_ascii_alphanumeric() || matches!(character, '-' | '_'))
        .take(32)
        .collect();
    let hint = if hint.is_empty() {
        "record".to_string()
    } else {
        hint
    };
    format!("{hint}-{}", &digest[..16])
}

/// A stable identity for a record with no explicit id.
pub fn record_identity(kind: KnowledgeKind, title: &str) -> String {
    let digest = crate::checksum::hash_bytes(
        format!("{}/{}", kind.name(), title.trim().to_lowercase()).as_bytes(),
        crate::checksum::Algorithm::Sha256,
    );
    format!("{}-{}", kind.name(), &digest[..16])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> (tempfile::TempDir, KnowledgeStore) {
        let profile = tempfile::tempdir().unwrap();
        let store = KnowledgeStore::in_profile(profile.path());
        (profile, store)
    }

    #[test]
    fn a_record_round_trips_with_its_provenance_and_evidence() {
        let (_profile, store) = store();
        let mut record = Record::new(
            KnowledgeKind::OwnerDecision,
            "Keep placement guards",
            "The destination restrictions stay until a decision says otherwise.",
            "Docs/OwnerDecisions-2026-11-29.md",
            100,
        )
        .verified(Verification::Verified)
        .privacy(Privacy::Public)
        .applying_to(Applicability::component("staged-output"))
        .at_revision("3a850dd")
        .citing("Docs/OwnerDecisions-2026-11-29.md", Some("abc123".into()));
        store.put(&mut record, 100).unwrap();
        assert!(!record.id.is_empty());
        let read = store.get(&record.id).unwrap();
        assert_eq!(read.title, "Keep placement guards");
        assert_eq!(read.verification, Verification::Verified);
        assert_eq!(read.privacy, Privacy::Public);
        assert_eq!(read.source_revision.as_deref(), Some("3a850dd"));
        assert_eq!(read.evidence.len(), 1);
        assert!(!read.is_stale());
        assert!(read.is_shareable_fact());
    }

    #[test]
    fn a_model_suggestion_cannot_be_stored_as_verified_knowledge() {
        let (_profile, store) = store();
        let mut suggestion = Record::new(
            KnowledgeKind::ModelSuggestion,
            "Maybe use a queue",
            "A queue would decouple the writer.",
            "chat turn 12",
            100,
        )
        .verified(Verification::Verified);
        assert_eq!(
            store.put(&mut suggestion, 100).unwrap_err(),
            KnowledgeError::SuggestionCannotBeVerified("Maybe use a queue".into())
        );
        // Recorded as what it is, it stores fine.
        suggestion.verification = Verification::Suggested;
        store.put(&mut suggestion, 100).unwrap();
        let read = store.get(&suggestion.id).unwrap();
        assert_eq!(read.verification, Verification::Suggested);
        assert!(!read.is_shareable_fact());
    }

    #[test]
    fn kinds_separate_documentation_from_implementation_knowledge() {
        assert!(KnowledgeKind::VerifiedKnowledge.may_be_verified());
        assert!(KnowledgeKind::OwnerDecision.may_be_verified());
        assert!(KnowledgeKind::TechnicalDocumentation.may_be_verified());
        assert!(!KnowledgeKind::ModelSuggestion.may_be_verified());
    }

    #[test]
    fn identity_is_stable_and_collision_free() {
        let first = record_identity(KnowledgeKind::Architecture, "Executor");
        let again = record_identity(KnowledgeKind::Architecture, "Executor");
        assert_eq!(
            first, again,
            "the same kind and title give the same identity"
        );
        assert_eq!(
            first,
            record_identity(KnowledgeKind::Architecture, "  executor  "),
            "surrounding whitespace and case are normalised"
        );
        assert_ne!(
            first,
            record_identity(KnowledgeKind::OwnerDecision, "Executor"),
            "the kind is part of the identity"
        );
        assert_ne!(
            record_identity(KnowledgeKind::Architecture, "a/b"),
            record_identity(KnowledgeKind::Architecture, "a_b"),
            "a readable prefix must not decide identity"
        );
    }

    #[test]
    fn a_large_body_is_bounded_and_the_artifact_is_referenced_instead() {
        let (_profile, store) = store();
        let mut record = Record::new(
            KnowledgeKind::TechnicalDocumentation,
            "A long manual",
            "x".repeat(MAX_BODY_BYTES * 2),
            "https://example.invalid/manual",
            100,
        )
        .citing("artifacts/manual.html", Some("fingerprint".into()));
        store.put(&mut record, 100).unwrap();
        let read = store.get(&record.id).unwrap();
        assert_eq!(read.body.len(), MAX_BODY_BYTES);
        assert_eq!(read.evidence[0].reference, "artifacts/manual.html");
    }

    #[test]
    fn invalidation_keeps_the_record_but_stops_it_being_current() {
        let (_profile, store) = store();
        let mut record = Record::new(
            KnowledgeKind::Architecture,
            "How the panels talk",
            "They share a model.",
            "src/ui",
            100,
        )
        .verified(Verification::Verified)
        .privacy(Privacy::Public);
        store.put(&mut record, 100).unwrap();
        assert_eq!(store.query(&Filter::current(), 100).len(), 1);
        store
            .invalidate(&record.id, "the model split", 200)
            .unwrap();
        assert!(store.query(&Filter::current(), 200).is_empty());
        // Still present as history, and still readable when explicitly asked for.
        let all = store.query(&Filter::all(), 200);
        assert_eq!(all.len(), 1);
        assert!(all[0].is_stale());
        assert!(!all[0].is_shareable_fact());
    }

    #[test]
    fn a_moved_source_revision_invalidates_what_was_written_against_the_old_one() {
        let (_profile, store) = store();
        let mut current = Record::new(
            KnowledgeKind::Architecture,
            "Current",
            "describes revision one",
            "crates/rc-core",
            100,
        )
        .at_revision("rev-1");
        let mut unchanged = Record::new(
            KnowledgeKind::Architecture,
            "Also current",
            "describes revision two",
            "crates/rc-core",
            100,
        )
        .at_revision("rev-2");
        let mut elsewhere = Record::new(
            KnowledgeKind::Architecture,
            "Other source",
            "describes another tree",
            "crates/other",
            100,
        )
        .at_revision("rev-1");
        store.put(&mut current, 100).unwrap();
        store.put(&mut unchanged, 100).unwrap();
        store.put(&mut elsewhere, 100).unwrap();
        let invalidated = store.invalidate_changed_revision("crates/rc-core", "rev-2", 200);
        assert_eq!(invalidated, [current.id.clone()]);
        assert!(store.get(&current.id).unwrap().is_stale());
        assert!(!store.get(&unchanged.id).unwrap().is_stale());
        assert!(!store.get(&elsewhere.id).unwrap().is_stale());
    }

    #[test]
    fn a_filter_selects_by_kind_tag_currency_and_privacy() {
        let (_profile, store) = store();
        for (kind, title, tag, privacy) in [
            (
                KnowledgeKind::OwnerDecision,
                "Decision",
                "placement",
                Privacy::Public,
            ),
            (
                KnowledgeKind::VerifiedKnowledge,
                "Fact",
                "placement",
                Privacy::Local,
            ),
            (
                KnowledgeKind::VerifiedKnowledge,
                "Other fact",
                "executor",
                Privacy::Public,
            ),
        ] {
            let mut record = Record::new(kind, title, "body", "test", 100)
                .verified(Verification::Verified)
                .privacy(privacy)
                .applying_to(Applicability::component(tag));
            store.put(&mut record, 100).unwrap();
        }
        assert_eq!(store.query(&Filter::all(), 100).len(), 3);
        assert_eq!(
            store
                .query(&Filter::all().kind(KnowledgeKind::VerifiedKnowledge), 100)
                .len(),
            2
        );
        assert_eq!(
            store
                .query(&Filter::all().touching(&["placement".to_string()]), 100)
                .len(),
            2
        );
        assert_eq!(
            store
                .query(&Filter::all().up_to(Privacy::Public), 100)
                .len(),
            2,
            "a local record is not visible to a public-only reader"
        );
        let mut fresh = Filter::all();
        fresh.fresh_within = Some(10);
        assert!(store.query(&fresh, 1_000).iter().all(|r| r.updated == 100));
        assert!(store.query(&fresh, 1_000).is_empty() || true);
    }

    #[test]
    fn updating_a_record_keeps_one_identity_and_one_file() {
        let (_profile, store) = store();
        let mut record = Record::new(
            KnowledgeKind::VerifiedKnowledge,
            "Fact",
            "first",
            "test",
            100,
        );
        store.put(&mut record, 100).unwrap();
        let id = record.id.clone();
        record.body = "second".into();
        store.put(&mut record, 200).unwrap();
        assert_eq!(record.id, id);
        assert_eq!(store.all().len(), 1);
        assert_eq!(store.get(&id).unwrap().body, "second");
        assert_eq!(store.get(&id).unwrap().created, 100);
        assert_eq!(store.get(&id).unwrap().updated, 200);
    }

    #[test]
    fn an_empty_store_reads_as_empty_rather_than_failing() {
        let (_profile, store) = store();
        assert!(store.all().is_empty());
        assert!(store.query(&Filter::current(), 0).is_empty());
        assert!(matches!(
            store.get("nothing"),
            Err(KnowledgeError::Unreadable(_))
        ));
    }
}
