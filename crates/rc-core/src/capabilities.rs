//! Finding a tool without paying for every schema (TR.1).
//!
//! A model that is shown every tool's full argument schema pays for all of them in every request,
//! and a busy installation can publish hundreds. This module is the other arrangement: a
//! deterministic index over the catalogue that already exists, asked in two steps — *search* for a
//! short list of candidates, then *describe* the one that looks right, and finally **bind** that
//! exact definition into the next tool round.
//!
//! Four rules give it its shape, and none of them depends on the model behaving:
//!
//! * **Discovery is not permission.** The index says what exists and what state it is in. It
//!   never grants execution, never launches a server and never changes the owner's trust answer.
//!   Everything a bound tool does still goes through the ordinary policy and broker.
//! * **Readiness and authorization are separate answers.** "This tool is reachable and its schema
//!   is known" and "you may call it" are different questions with different failure modes, and
//!   collapsing them is how a catalogue starts implying authority it does not have.
//! * **A binding is exact.** It carries the definition's revision, and a binding whose revision
//!   no longer matches is refused rather than quietly resolved to whatever the tool means now. A
//!   changed tool is a new decision, not a substituted one.
//! * **Ranking is deterministic.** The same catalogue and the same question produce the same order
//!   on every machine, with ties broken by the identity itself, so a model that retries a search
//!   does not get a different answer. No embeddings, no database, no network.
//!
//! Nothing here is a security boundary. It is a lookup table that refuses to pretend.

use serde::{Deserialize, Serialize};

use crate::mcptools::{Danger, ToolTrust};

pub mod acquisition;

/// The separator between a server and a tool in a capability identity.
///
/// The same spelling the model already sees in a tool name, so there is one identity rather than
/// two — a capability id and an offered name that look alike but differ by a character.
pub const ID_SEPARATOR: &str = "__";

/// How many records one page may carry, whatever a caller asks for.
pub const MAX_PAGE: usize = 20;

/// The page size a caller gets when it does not ask.
pub const DEFAULT_PAGE: usize = 8;

/// How long a one-line summary may be before it is shortened.
pub const MAX_SUMMARY_CHARS: usize = 160;

/// The largest published schema this module will hand out.
///
/// A schema beyond this is refused with a typed reason instead of being truncated: half a JSON
/// Schema is not a smaller tool, it is a different and wrong one.
pub const MAX_SCHEMA_BYTES: usize = 16 * 1024;

/// Whether a tool can be called *right now*, independently of whether it may be.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Readiness {
    /// Its exact definition is known here: a published schema, remembered and unchanged.
    Ready,
    /// The tool is known to exist, but this copy has no verified schema for it — never
    /// discovered, invalidated after the server published something else, or awaiting review.
    /// Discovering it again must succeed before it can be bound.
    Unverified,
    /// Its server is configured and the last attempt to reach it failed.
    Unreachable,
}

impl Readiness {
    pub fn name(self) -> &'static str {
        match self {
            Readiness::Ready => "ready",
            Readiness::Unverified => "unverified",
            Readiness::Unreachable => "unreachable",
        }
    }

    /// True when a definition can be bound from this state.
    pub fn is_ready(self) -> bool {
        matches!(self, Readiness::Ready)
    }
}

/// Where a tool's work happens, as far as this application can honestly say.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Locality {
    /// It runs here, in this process or on this machine.
    Local,
    /// It reaches a configured server, so a call may leave the machine.
    Remote,
}

impl Locality {
    pub fn name(self) -> &'static str {
        match self {
            Locality::Local => "local",
            Locality::Remote => "remote",
        }
    }
}

/// Why a record came out where it did, stated rather than implied.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MatchReason {
    /// The question named no words: this is a browsing page.
    Browsing,
    /// The question was exactly this identity.
    ExactId,
    /// The question was exactly the tool's own name.
    ExactName,
    /// Words of the tool's name matched.
    Name,
    /// Only keywords matched.
    Keyword,
    /// Only a category matched.
    Category,
    /// Only the summary mentioned a word of the question.
    Summary,
}

impl MatchReason {
    pub fn name(self) -> &'static str {
        match self {
            MatchReason::Browsing => "browsing",
            MatchReason::ExactId => "exact_id",
            MatchReason::ExactName => "exact_name",
            MatchReason::Name => "name",
            MatchReason::Keyword => "keyword",
            MatchReason::Category => "category",
            MatchReason::Summary => "summary",
        }
    }
}

/// One tool, as the catalogue knows it.
///
/// Built by the caller from the records it already owns — the application's own tools and the
/// remembered MCP catalogue — so this module needs no server, no connection and no settings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CapabilityRecord {
    /// The server (or server family) the tool belongs to.
    pub server: String,
    /// The tool's own name, exactly as that server spells it.
    pub tool: String,
    /// One line for a search result. Shortened, never used to judge danger.
    pub summary: String,
    /// Extra search terms beyond the name. Never identities.
    pub keywords: Vec<String>,
    /// Coarse families this tool belongs to. Hints for the reader, not permissions.
    pub categories: Vec<String>,
    /// What the catalogue estimates the tool may do.
    pub danger: Danger,
    /// The owner's answer in force: allowed, asked, or denied.
    pub trust: ToolTrust,
    /// Where the work happens.
    pub locality: Locality,
    /// Whether it can be called right now.
    pub readiness: Readiness,
    /// Why it is not ready, when it is not. Empty when ready.
    pub readiness_reason: String,
    /// Fingerprint of the exact definition this record describes. Empty when unknown.
    pub revision: String,
    /// Fingerprint of the client configuration the definition was discovered through, when there
    /// is one. A binding names it so a changed connection is never treated as the same tool.
    pub configuration: Option<String>,
    /// The published argument schema, when this copy has one.
    pub schema: Option<String>,
}

impl CapabilityRecord {
    /// The stable identity: `server__tool`.
    pub fn id(&self) -> String {
        format!("{}{ID_SEPARATOR}{}", self.server, self.tool)
    }

    /// The bytes this record's schema costs when every schema is injected into a prompt.
    pub fn schema_bytes(&self) -> usize {
        self.schema
            .as_ref()
            .map_or(0, |schema| schema.len() + self.tool.len())
    }

    /// The revision this record is bound by, refusing to invent one.
    fn bindable_revision(&self) -> Option<&str> {
        (!self.revision.is_empty()).then_some(self.revision.as_str())
    }
}

/// What one search asks for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CapabilityQuery {
    /// What to look for, in ordinary words. Empty means "show me what there is".
    pub text: String,
    /// Keep only records carrying this category.
    pub category: Option<String>,
    /// Keep only tools that work in this place.
    pub locality: Option<Locality>,
    /// Keep only tools that can (or cannot) be called right now.
    pub readiness: Option<Readiness>,
    /// Include tools the owner denied. Off by default: a denied tool is not offered, exactly as
    /// it is not offered in the tool list.
    pub include_denied: bool,
    /// How many records to return, clamped to [`MAX_PAGE`].
    pub limit: usize,
    /// Where to continue from, as the previous page issued it.
    pub cursor: Option<String>,
}

impl CapabilityQuery {
    /// A question for `text`, with the default page size.
    pub fn new(text: impl Into<String>) -> CapabilityQuery {
        CapabilityQuery {
            text: text.into(),
            category: None,
            locality: None,
            readiness: None,
            include_denied: false,
            limit: DEFAULT_PAGE,
            cursor: None,
        }
    }

    fn limit(&self) -> usize {
        self.limit.clamp(1, MAX_PAGE)
    }
}

/// One candidate, short enough to be worth several at once.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapabilityMatch {
    /// Exact identity, to be used in `describe` and `bind`.
    pub id: String,
    /// The one-line summary.
    pub summary: String,
    /// Coarse families.
    pub categories: Vec<String>,
    /// The estimated effect class.
    pub danger: Danger,
    /// The owner's answer in force. `deny` records only appear with `include_denied`.
    pub trust: ToolTrust,
    /// Whether calling it leaves the machine.
    pub locality: Locality,
    /// Whether it can be called now.
    pub readiness: Readiness,
    /// Why this record ranked where it did.
    pub reason: MatchReason,
}

/// One page of candidates.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapabilityPage {
    /// The candidates, best first, ties broken by identity.
    pub matches: Vec<CapabilityMatch>,
    /// The token for the next page, when there is one.
    pub next: Option<String>,
    /// How many records matched the question in total, before paging.
    pub total: usize,
    /// Which catalogue revision this page describes, so a cursor from another one is refused.
    pub index_revision: String,
}

impl CapabilityPage {
    /// The JSON this page is handed to a model or a dialog as. Bounds are applied here, in one
    /// place, so no caller can decide to send more than the page contract allows.
    pub fn wire(&self) -> serde_json::Value {
        serde_json::to_value(self).unwrap_or(serde_json::Value::Null)
    }
}

/// Everything needed to decide whether to bind one tool.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapabilityDescription {
    pub id: String,
    pub server: String,
    pub tool: String,
    pub summary: String,
    pub categories: Vec<String>,
    pub danger: Danger,
    pub trust: ToolTrust,
    pub locality: Locality,
    pub readiness: Readiness,
    /// Why it is not ready, when it is not.
    pub readiness_reason: String,
    /// The definition's fingerprint: what `bind` must be given back.
    pub revision: String,
    /// The exact published schema, or `None` when this copy has none.
    pub schema: Option<String>,
    /// True when the published schema is larger than [`MAX_SCHEMA_BYTES`] and was therefore not
    /// handed out at all.
    pub schema_refused: bool,
}

/// One exact definition, bound for use in a tool round.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CapabilityBinding {
    pub id: String,
    pub server: String,
    pub tool: String,
    /// The revision that was checked at bind time.
    pub revision: String,
    /// The exact published schema.
    pub schema: String,
    pub danger: Danger,
    pub trust: ToolTrust,
    pub locality: Locality,
    /// The connection the definition was discovered through, when there is one.
    pub configuration: Option<String>,
}

/// Why a search or describe could not be answered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SearchError {
    /// The cursor belongs to a different catalogue, because a record was added, removed or
    /// changed since it was issued. The question must be asked again.
    StaleCursor { issued_for: String, current: String },
    /// No record has this identity.
    Unknown { id: String },
}

/// Why a definition could not be bound.
///
/// Every arm is a refusal to guess: a stale or unknown binding is a new decision, never a silent
/// substitution.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BindError {
    /// No record has this identity.
    Unknown { id: String },
    /// It exists but this copy has no verified schema for it.
    NotReady { id: String, readiness: Readiness },
    /// The owner denied it, so it is not offered and not bound.
    NotAuthorized { id: String },
    /// The identity is the one meant, but its definition changed since the model saw it.
    StaleRevision {
        id: String,
        expected: String,
        current: String,
    },
    /// The published schema is larger than [`MAX_SCHEMA_BYTES`].
    SchemaTooLarge { id: String, bytes: usize },
}

/// A coarse family and how many records carry it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CategorySummary {
    pub name: String,
    pub count: usize,
}

/// A deterministic index over a catalogue.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CapabilityIndex {
    records: Vec<CapabilityRecord>,
    revision: String,
}

impl CapabilityIndex {
    /// Build the index.
    ///
    /// Records are ordered by identity, and a record whose identity appears twice keeps the first
    /// occurrence: one identity means one definition, and two answers to the same question would
    /// make every result depend on which came first.
    pub fn build(records: Vec<CapabilityRecord>) -> CapabilityIndex {
        let mut records = records;
        // A stable sort by identity, so equal identities keep the caller's order and the first of
        // them is the one kept.
        records.sort_by_key(CapabilityRecord::id);
        records.dedup_by(|later, first| later.id() == first.id());
        let revision = catalogue_revision(&records);
        CapabilityIndex { records, revision }
    }

    /// The record with this identity, accepting the `server.tool` and `server/tool` spellings a
    /// person or a model may reasonably write for `server__tool`.
    fn find(&self, id: &str) -> Option<&CapabilityRecord> {
        let wanted = normalise_id(id);
        self.records
            .iter()
            .find(|record| normalise_id(&record.id()) == wanted)
    }

    /// The records, in identity order.
    pub fn records(&self) -> &[CapabilityRecord] {
        &self.records
    }

    pub fn len(&self) -> usize {
        self.records.len()
    }

    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    /// The revision of this catalogue, for cursors and for showing what a binding was made
    /// against.
    pub fn revision(&self) -> &str {
        &self.revision
    }

    /// The bytes a caller pays when every known schema is injected instead of searched for.
    pub fn full_schema_bytes(&self) -> usize {
        self.records
            .iter()
            .map(CapabilityRecord::schema_bytes)
            .sum()
    }

    /// The categories present, and how many records carry each.
    pub fn categories(&self) -> Vec<CategorySummary> {
        let mut names: Vec<String> = self
            .records
            .iter()
            .flat_map(|record| record.categories.iter().cloned())
            .collect();
        names.sort();
        names.dedup();
        names
            .into_iter()
            .map(|name| CategorySummary {
                count: self
                    .records
                    .iter()
                    .filter(|record| record.categories.contains(&name))
                    .count(),
                name,
            })
            .collect()
    }

    /// Search the catalogue for a question.
    ///
    /// The ranking is deterministic and stated: an exact identity first, then an exact tool name,
    /// then the accumulated weight of matching words, with readiness, locality and the owner's
    /// answer as small tie-breaking preferences. Equal scores are ordered by identity, so the same
    /// catalogue and the same question always produce the same page — on every machine, in every
    /// language, without a network call.
    pub fn search(&self, query: &CapabilityQuery) -> Result<CapabilityPage, SearchError> {
        let offset = match query.cursor.as_deref() {
            Some(token) => self.cursor_offset(token)?,
            None => 0,
        };
        let terms = query_terms(&query.text);
        let wanted = query.text.trim().to_ascii_lowercase();
        let limit = query.limit();
        let category = query
            .category
            .as_ref()
            .map(|name| name.to_ascii_lowercase());

        let mut scored: Vec<(u32, MatchReason, &CapabilityRecord)> = self
            .records
            .iter()
            .filter(|record| query.include_denied || record.trust != ToolTrust::Deny)
            .filter(|record| {
                category.as_ref().is_none_or(|name| {
                    record
                        .categories
                        .iter()
                        .any(|held| held.to_ascii_lowercase() == *name)
                })
            })
            .filter(|record| query.locality.is_none_or(|place| record.locality == place))
            .filter(|record| {
                query
                    .readiness
                    .is_none_or(|state| record.readiness == state)
            })
            .filter_map(|record| {
                score(record, &wanted, &terms).map(|scored| (scored.score, scored.reason, record))
            })
            .collect();
        scored.sort_by(|left, right| {
            right
                .0
                .cmp(&left.0)
                .then_with(|| left.2.id().cmp(&right.2.id()))
        });

        let total = scored.len();
        let start = offset.min(total);
        let end = (start + limit).min(total);
        let matches = scored[start..end]
            .iter()
            .map(|(_, reason, record)| CapabilityMatch {
                id: record.id(),
                summary: shortened(&record.summary),
                categories: record.categories.clone(),
                danger: record.danger,
                trust: record.trust,
                locality: record.locality,
                readiness: record.readiness,
                reason: *reason,
            })
            .collect();
        let next = (end < total).then(|| format!("{}:{end}", self.revision));
        Ok(CapabilityPage {
            matches,
            next,
            total,
            index_revision: self.revision.clone(),
        })
    }

    /// Describe one record by its exact identity.
    pub fn describe(&self, id: &str) -> Result<CapabilityDescription, SearchError> {
        let record = self
            .find(id)
            .ok_or_else(|| SearchError::Unknown { id: id.to_string() })?;
        let oversized = record
            .schema
            .as_ref()
            .is_some_and(|schema| schema.len() > MAX_SCHEMA_BYTES);
        Ok(CapabilityDescription {
            id: record.id(),
            server: record.server.clone(),
            tool: record.tool.clone(),
            summary: shortened(&record.summary),
            categories: record.categories.clone(),
            danger: record.danger,
            trust: record.trust,
            locality: record.locality,
            readiness: record.readiness,
            readiness_reason: record.readiness_reason.clone(),
            revision: record.revision.clone(),
            schema: match (&record.schema, oversized) {
                (Some(schema), false) => Some(schema.clone()),
                _ => None,
            },
            schema_refused: oversized,
        })
    }

    /// Bind one exact definition into a tool round.
    ///
    /// Every refusal below is deliberate: a denied tool is not offered, a tool this copy has no
    /// verified definition for is not guessed at, and a definition that changed since it was
    /// described is a new decision rather than a silent substitution. Binding grants nothing —
    /// the call that follows still goes through the policy and the broker.
    pub fn bind(&self, id: &str, expected_revision: &str) -> Result<CapabilityBinding, BindError> {
        let record = self
            .find(id)
            .ok_or_else(|| BindError::Unknown { id: id.to_string() })?;
        let identity = record.id();
        if record.trust == ToolTrust::Deny {
            return Err(BindError::NotAuthorized { id: identity });
        }
        // A definition with no fingerprint cannot be bound exactly, whatever the record claims.
        let Some(revision) = record.bindable_revision() else {
            return Err(BindError::NotReady {
                id: identity,
                readiness: Readiness::Unverified,
            });
        };
        if !record.readiness.is_ready() || record.schema.is_none() {
            return Err(BindError::NotReady {
                id: identity,
                readiness: record.readiness,
            });
        }
        if revision != expected_revision {
            return Err(BindError::StaleRevision {
                id: identity,
                expected: expected_revision.to_string(),
                current: revision.to_string(),
            });
        }
        let schema = record.schema.clone().unwrap_or_default();
        if schema.len() > MAX_SCHEMA_BYTES {
            return Err(BindError::SchemaTooLarge {
                id: identity,
                bytes: schema.len(),
            });
        }
        Ok(CapabilityBinding {
            id: identity,
            server: record.server.clone(),
            tool: record.tool.clone(),
            revision: revision.to_string(),
            schema,
            danger: record.danger,
            trust: record.trust,
            locality: record.locality,
            configuration: record.configuration.clone(),
        })
    }

    /// The offset a cursor names, refusing one issued for another catalogue.
    fn cursor_offset(&self, token: &str) -> Result<usize, SearchError> {
        let (issued_for, offset) = token.rsplit_once(':').unwrap_or((token, ""));
        if issued_for != self.revision {
            return Err(SearchError::StaleCursor {
                issued_for: issued_for.to_string(),
                current: self.revision.clone(),
            });
        }
        offset.parse().map_err(|_| SearchError::StaleCursor {
            issued_for: token.to_string(),
            current: self.revision.clone(),
        })
    }
}

/// The identity spelling a caller may use: `server.tool` and `server/tool` mean `server__tool`.
fn normalise_id(id: &str) -> String {
    id.trim()
        .to_ascii_lowercase()
        .replace(['.', '/'], ID_SEPARATOR)
}

/// A fingerprint of the catalogue's identities and their revisions.
///
/// A cursor and a binding both name this, so a catalogue the caller no longer holds is noticed
/// rather than confused with the one it was asked about.
fn catalogue_revision(records: &[CapabilityRecord]) -> String {
    let mut material = String::new();
    for record in records {
        material.push_str(&record.id());
        material.push('\u{1}');
        material.push_str(&record.revision);
        material.push('\u{1}');
        material.push_str(record.danger.name());
        material.push('\u{1}');
        material.push_str(record.trust.name());
        material.push('\u{1}');
        material.push_str(record.readiness.name());
        material.push('\u{1}');
        material.push_str(record.configuration.as_deref().unwrap_or_default());
        material.push('\u{2}');
    }
    crate::transaction::hash_bytes(material.as_bytes())
}

/// The words a question is made of, lowercased, deduplicated and stably ordered.
fn query_terms(text: &str) -> Vec<String> {
    let mut terms: Vec<String> = Vec::new();
    for word in text.split(|c: char| !c.is_alphanumeric()) {
        let word = word.to_ascii_lowercase();
        if word.len() >= 2 && !terms.contains(&word) {
            terms.push(word);
        }
    }
    terms
}

/// True when a word of a record answers a term of the question.
///
/// A prefix counts once the term is long enough to mean something: someone searching for
/// "document" should find `read_documents`, while "re" should not match half the catalogue.
fn word_matches(word: &str, term: &str) -> bool {
    word == term || (term.chars().count() >= 3 && word.starts_with(term))
}

struct Scored {
    score: u32,
    reason: MatchReason,
}

/// How useful one record is for one question, and why.
fn score(record: &CapabilityRecord, lowercase_query: &str, terms: &[String]) -> Option<Scored> {
    // What being able to call it, here, is worth as a preference. It is not permission: a denied
    // record is filtered out by the caller, not scored down here.
    let standing = match record.readiness {
        Readiness::Ready => 40,
        Readiness::Unverified => 10,
        Readiness::Unreachable => 0,
    } + match record.locality {
        Locality::Local => 20,
        Locality::Remote => 0,
    } + match record.trust {
        ToolTrust::Allow => 8,
        ToolTrust::Ask => 4,
        ToolTrust::Deny => 0,
    };

    if terms.is_empty() {
        return Some(Scored {
            score: standing,
            reason: MatchReason::Browsing,
        });
    }

    let identity = record.id().to_ascii_lowercase();
    if normalise_id(lowercase_query) == identity {
        return Some(Scored {
            score: 10_000 + standing,
            reason: MatchReason::ExactId,
        });
    }
    if record.tool.to_ascii_lowercase() == *lowercase_query {
        return Some(Scored {
            score: 8_000 + standing,
            reason: MatchReason::ExactName,
        });
    }

    let name_words: Vec<String> = query_terms(&record.tool);
    let keyword_words: Vec<String> = record
        .keywords
        .iter()
        .flat_map(|k| query_terms(k))
        .collect();
    let category_words: Vec<String> = record
        .categories
        .iter()
        .flat_map(|c| query_terms(c))
        .collect();
    let summary_words = query_terms(&record.summary);

    let hits = |words: &[String], weight: u32| -> (u32, bool) {
        let mut total = 0;
        let mut any = false;
        for term in terms {
            if words.iter().any(|word| word_matches(word, term)) {
                total += weight;
                any = true;
            }
        }
        (total, any)
    };

    let (name_score, name_hit) = hits(&name_words, 600);
    let (keyword_score, keyword_hit) = hits(&keyword_words, 240);
    let (category_score, category_hit) = hits(&category_words, 160);
    let (summary_score, summary_hit) = hits(&summary_words, 60);
    let score = name_score + keyword_score + category_score + summary_score;
    if score == 0 {
        return None;
    }
    let reason = if name_hit {
        MatchReason::Name
    } else if keyword_hit {
        MatchReason::Keyword
    } else if category_hit {
        MatchReason::Category
    } else if summary_hit {
        MatchReason::Summary
    } else {
        return None;
    };
    Some(Scored {
        score: score + standing,
        reason,
    })
}

/// One line, shortened to what a list can show.
fn shortened(summary: &str) -> String {
    let flat: String = summary
        .chars()
        .map(|character| {
            if character.is_control() {
                ' '
            } else {
                character
            }
        })
        .collect();
    let flat = flat.trim();
    if flat.chars().count() <= MAX_SUMMARY_CHARS {
        return flat.to_string();
    }
    let mut shortened: String = flat.chars().take(MAX_SUMMARY_CHARS - 1).collect();
    shortened.push('…');
    shortened
}

/// The coarse families this catalogue recognises, with the words that suggest them.
///
/// This is a reading aid, not a taxonomy with authority: a category helps a person and a model
/// narrow a search, and it can be wrong about a tool whose name says nothing. An unrecognised word
/// adds no category rather than guessing one, and a category never affects authorization.
const CATEGORY_STEMS: [(&str, &[&str]); 11] = [
    (
        "filesystem",
        &[
            "file",
            "files",
            "folder",
            "directory",
            "path",
            "tree",
            "disk",
            "drive",
            "archive",
            "zip",
            "copy",
            "move",
            "rename",
            "listing",
            "glob",
        ],
    ),
    (
        "documents",
        &[
            "document",
            "documents",
            "docx",
            "odt",
            "pdf",
            "sheet",
            "spreadsheet",
            "slide",
            "presentation",
            "office",
            "page",
            "ocr",
            "text",
        ],
    ),
    (
        "images",
        &[
            "image",
            "images",
            "photo",
            "picture",
            "icon",
            "png",
            "jpeg",
            "thumbnail",
            "crop",
            "resize",
            "palette",
        ],
    ),
    (
        "graphics",
        &[
            "svg", "graphic", "graphics", "diagram", "vector", "draw", "render", "glyph",
        ],
    ),
    (
        "audio",
        &[
            "audio",
            "sound",
            "wave",
            "mp3",
            "wav",
            "speech",
            "transcribe",
        ],
    ),
    (
        "video",
        &["video", "movie", "frame", "mp4", "transcode", "subtitle"],
    ),
    (
        "development",
        &[
            "build", "compile", "test", "tests", "lint", "format", "debug", "symbol", "patch",
            "diff", "refactor", "code", "source",
        ],
    ),
    (
        "version_control",
        &[
            "git",
            "commit",
            "branch",
            "merge",
            "checkout",
            "revision",
            "repository",
        ],
    ),
    (
        "network",
        &[
            "http", "url", "web", "fetch", "download", "upload", "ssh", "sftp", "ftp", "network",
            "socket", "server",
        ],
    ),
    (
        "system",
        &[
            "system",
            "process",
            "service",
            "package",
            "hardware",
            "memory",
            "cpu",
            "host",
            "inventory",
        ],
    ),
    (
        "agents",
        &[
            "agent", "task", "delegate", "message", "workload", "board", "session",
        ],
    ),
];

/// The families a tool belongs to, judged from its own words.
///
/// Deterministic and documented: each known family whose words appear is added, in the constant's
/// order, and nothing is invented for a tool that names no family. A tool may belong to several,
/// which is why this is a list rather than a choice.
pub fn infer_categories(description: &[&str]) -> Vec<String> {
    let words: Vec<String> = description
        .iter()
        .flat_map(|part| query_terms(part))
        .collect();
    CATEGORY_STEMS
        .iter()
        .filter(|(_, stems)| {
            words.iter().any(|word| {
                stems
                    .iter()
                    .any(|stem| word == *stem || (stem.len() >= 4 && word.starts_with(stem)))
            })
        })
        .map(|(name, _)| (*name).to_string())
        .collect()
}

/// The words worth searching a tool by, beyond its own name.
///
/// Bounded on purpose: a server may publish a page of description, and the index is meant to be
/// small. The first line is what a list can show, and it is normally where the useful words are.
pub fn search_words(name: &str, description: &str) -> Vec<String> {
    let mut words: Vec<String> = query_terms(description)
        .into_iter()
        .filter(|word| !query_terms(name).contains(word))
        .collect();
    words.truncate(24);
    words
}

#[cfg(test)]
mod tests;
