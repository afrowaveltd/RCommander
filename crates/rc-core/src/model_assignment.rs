//! Which model should do which kind of work — proposed, explained, and never applied on its own.
//!
//! The owner's standing complaint is that Models and Routes is too complicated for an experienced
//! technical user, and the answer is to move the complexity into the application rather than into a
//! help page. This module is that move for one concrete question: *given what this machine and these
//! providers can actually do, which binding should serve planning, programming, summarisation and the
//! rest — and why?*
//!
//! Four rules decide the shape of everything here.
//!
//! 1. **Eligibility before preference.** A candidate that cannot safely or practically do the work is
//!    removed first, and no suitability score can revive it. A cheaper model does not win a task whose
//!    material it may not see, a faster model does not win a task its context cannot hold, and a
//!    high-scoring model does not win a task it is not allowed to run.
//! 2. **Evidence, with its uncertainty.** Suitability is computed only from facts the catalogue,
//!    ledger, hardware discovery and measurements actually hold. Nothing is invented: a missing price,
//!    a missing benchmark, an unmeasured rate and an unknown memory fit are reported as missing and
//!    carry into the explanation, never silently scored as zero on one hand or as fine on the other.
//!    Parameter count is a signal, not a verdict.
//! 3. **A generation configuration, not only a model.** A proposal names the connection, the model and
//!    the constraints it would run with — including a reasoning setting *only* where the provider
//!    documented one. A capable model may be the right choice with high reasoning for planning and the
//!    right choice with low reasoning for routine work.
//! 4. **The owner decides.** Nothing here writes settings. [`propose`] takes the catalogue by shared
//!    reference and returns data; cancelling is simply not using it. A locked responsibility is an
//!    input, not something to re-litigate, so a later proposal optimises only what is still free.
//!
//! What this module deliberately is **not**: a router (that is [`crate::routing`], which decides one
//! request at a time against the owner's configured order), an admission gate (that stays
//! [`crate::admission`], enforced per request), or a settings store. The assignment it produces is
//! written through the existing `ModelCatalog::routes`, so a confirmed proposal and a hand-edited route
//! are the same kind of thing. Three levels stay distinct while sharing these contracts: the default
//! configuration recommendation here, project-specific worker selection (Phase 43) and runtime
//! selection and fallback (25.11) — this module is the first of the three.
//!
//! Automatic assignment is not an authorization. It never sends a byte, downloads a model, buys
//! capacity, starts a provider or widens a permission; a candidate that would need a reviewed start is
//! labelled as such and remains a proposal.

use crate::generation::{ReasoningOptions, ReasoningSetting, Support};
use crate::knowledge::Privacy;
use crate::locality::{Locality, LocalitySource};
use crate::model_catalog::{Capability, ModelCatalog, ModelProfile, RoutingPreference};
use crate::provider_fit::{self, CandidateFacts, Fit};
use std::collections::{BTreeMap, BTreeSet};

/// A kind of work the owner wants a model for.
///
/// These are the workload identifiers the routes already key on ([`RoutingPreference::task`]), so a
/// confirmed assignment is an ordinary route and nothing has to be migrated. They are deliberately
/// *responsibilities*, not models and not brands: which binding serves one is evidence, and changes
/// when the evidence does.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Responsibility {
    /// Planning, architecture and task decomposition.
    Planning,
    /// Difficult reasoning that is not code.
    ComplexReasoning,
    /// Writing code.
    Programming,
    /// Reviewing code someone else wrote.
    CodeReview,
    /// Diagnosing a failure and repairing it.
    Diagnosis,
    /// Reading the owner's own documents and files.
    DocumentAnalysis,
    /// Condensing material that already exists.
    Summarization,
    /// Sorting, labelling and other short judgements.
    Classification,
    /// Small routine operations: renaming, tidying, simple lookups.
    Routine,
    /// Translating between languages.
    Translation,
    /// Images and other non-text input.
    Multimodal,
}

impl Responsibility {
    /// Every responsibility, in the order a proposal presents them.
    pub const ALL: [Responsibility; 11] = [
        Responsibility::Planning,
        Responsibility::ComplexReasoning,
        Responsibility::Programming,
        Responsibility::CodeReview,
        Responsibility::Diagnosis,
        Responsibility::DocumentAnalysis,
        Responsibility::Summarization,
        Responsibility::Classification,
        Responsibility::Routine,
        Responsibility::Translation,
        Responsibility::Multimodal,
    ];

    /// The stable identifier, which is also the route task key.
    pub fn code(self) -> &'static str {
        match self {
            Responsibility::Planning => "planning",
            Responsibility::ComplexReasoning => "complex_reasoning",
            Responsibility::Programming => "programming",
            Responsibility::CodeReview => "code_review",
            Responsibility::Diagnosis => "diagnosis",
            Responsibility::DocumentAnalysis => "document_analysis",
            Responsibility::Summarization => "summarization",
            Responsibility::Classification => "classification",
            Responsibility::Routine => "routine",
            Responsibility::Translation => "translation",
            Responsibility::Multimodal => "multimodal",
        }
    }

    /// Ordinary words for the owner, translated by the surface.
    pub fn label_key(self) -> &'static str {
        match self {
            Responsibility::Planning => "assignment.role.planning",
            Responsibility::ComplexReasoning => "assignment.role.complex_reasoning",
            Responsibility::Programming => "assignment.role.programming",
            Responsibility::CodeReview => "assignment.role.code_review",
            Responsibility::Diagnosis => "assignment.role.diagnosis",
            Responsibility::DocumentAnalysis => "assignment.role.document_analysis",
            Responsibility::Summarization => "assignment.role.summarization",
            Responsibility::Classification => "assignment.role.classification",
            Responsibility::Routine => "assignment.role.routine",
            Responsibility::Translation => "assignment.role.translation",
            Responsibility::Multimodal => "assignment.role.multimodal",
        }
    }

    /// The responsibility a route task key names, when it names one.
    pub fn from_code(code: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|item| item.code() == code)
    }

    /// What this responsibility needs from a model, before any preference.
    pub fn requirement(self) -> Requirement {
        let text = BTreeSet::from([Capability::Text]);
        let with = |extra: Capability| {
            let mut set = text.clone();
            set.insert(extra);
            set
        };
        let (capabilities, context_tokens, output_tokens, reasoning) = match self {
            // Planning writes long plans and reads the whole request, so it needs room and is the one
            // place where reasoning is actively worth having — but "preferred", never "required",
            // because the provider may not expose a reasoning control at all.
            Responsibility::Planning => (text.clone(), 16_384, 4_096, ReasoningNeed::Preferred),
            Responsibility::ComplexReasoning => (
                with(Capability::Reasoning),
                8_192,
                4_096,
                ReasoningNeed::Preferred,
            ),
            Responsibility::Programming => (
                with(Capability::Coding),
                16_384,
                4_096,
                ReasoningNeed::Indifferent,
            ),
            Responsibility::CodeReview => (
                with(Capability::Coding),
                8_192,
                4_096,
                ReasoningNeed::Preferred,
            ),
            Responsibility::Diagnosis => (
                with(Capability::Coding),
                8_192,
                2_048,
                ReasoningNeed::Preferred,
            ),
            // The largest requirement here on purpose: analysing the owner's own files means reading
            // them, and a 4k window is where this quietly fails.
            Responsibility::DocumentAnalysis => {
                (text.clone(), 32_768, 4_096, ReasoningNeed::Indifferent)
            }
            Responsibility::Summarization => {
                (text.clone(), 16_384, 2_048, ReasoningNeed::Indifferent)
            }
            // Short judgements on a bounded input: the cheapest thing that is reliable is the right
            // thing, and an expensive model is not better at it.
            Responsibility::Classification => {
                (text.clone(), 4_096, 512, ReasoningNeed::Indifferent)
            }
            Responsibility::Routine => (text.clone(), 4_096, 1_024, ReasoningNeed::Indifferent),
            Responsibility::Translation => (
                with(Capability::Translation),
                4_096,
                2_048,
                ReasoningNeed::Indifferent,
            ),
            Responsibility::Multimodal => (
                with(Capability::ImageInput),
                8_192,
                2_048,
                ReasoningNeed::Indifferent,
            ),
        };
        Requirement {
            responsibility: self,
            privacy: Privacy::Public,
            capabilities,
            context_tokens,
            output_tokens,
            max_price_class: None,
            reasoning,
            locality: LocalityNeed::Any,
        }
    }
}

/// Whether a reasoning control matters for a responsibility.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReasoningNeed {
    /// Any supported behaviour is fine.
    Indifferent,
    /// Worth having where the provider documents it; never a reason to exclude a candidate.
    Preferred,
}

/// Whether material may leave this computer.
///
/// This is the *caller's* statement about the work, not the application's opinion about the model: the
/// default configuration recommendation may be used for public work, and a project that handles
/// private documents says so here. Nothing in this module widens it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LocalityNeed {
    /// Either kind of binding is acceptable.
    Any,
    /// Only inference that is established as running on this computer.
    OnDevice,
}

/// What one responsibility needs. A caller may tighten a field the owner's project requires; it may
/// never loosen one that protects material.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Requirement {
    pub responsibility: Responsibility,
    /// The most sensitive material the work will contain.
    pub privacy: Privacy,
    /// Interface features the work needs. `Text` is always included.
    pub capabilities: BTreeSet<Capability>,
    /// The prompt must fit this many tokens.
    pub context_tokens: u64,
    /// The answer must fit this many tokens.
    pub output_tokens: u64,
    /// The most the owner will pay, in the catalogue's relative price class.
    pub max_price_class: Option<u8>,
    pub reasoning: ReasoningNeed,
    pub locality: LocalityNeed,
}

impl Requirement {
    /// The default requirement for one responsibility.
    pub fn of(responsibility: Responsibility) -> Self {
        responsibility.requirement()
    }

    /// The same requirement, with material that must not leave this computer.
    ///
    /// A restriction, in the only direction this API has: it adds a condition and removes nothing.
    pub fn private(mut self) -> Self {
        self.privacy = Privacy::Private;
        self.locality = LocalityNeed::OnDevice;
        self
    }

    /// The same requirement, bounded by the owner's willingness to pay.
    pub fn costing_at_most(mut self, price_class: u8) -> Self {
        self.max_price_class = Some(price_class);
        self
    }

    /// The same requirement, for a smaller or larger task than the default.
    pub fn fitting(mut self, context_tokens: u64, output_tokens: u64) -> Self {
        self.context_tokens = context_tokens;
        self.output_tokens = output_tokens;
        self
    }

    /// The neutral requirement this maps onto, so the existing evaluation decides the shared rules
    /// rather than a second implementation of them.
    ///
    /// [`crate::provider_fit`] already answers disabled, privacy, capability, reachability, quota,
    /// context and price; this module adds the questions it does not ask (output capacity, memory,
    /// whether the engine can be started at all) instead of repeating those seven.
    pub fn neutral(&self) -> provider_fit::Requirement {
        // Text is the baseline interface everywhere; the interesting requirement is an extra one.
        let capability = self
            .capabilities
            .iter()
            .copied()
            .find(|capability| *capability != Capability::Text);
        provider_fit::Requirement {
            privacy: self.privacy,
            capability,
            tokens: Some(self.context_tokens.max(self.output_tokens)),
            max_price_class: self.max_price_class,
        }
    }
}

/// Whether a candidate can be used at all right now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Availability {
    /// The provider answered, or is an on-device engine already serving requests.
    Ready,
    /// The engine is not running but this build can start it, and the owner already authorized
    /// repeating that start without another question.
    StartableAuthorized,
    /// The engine is not running; starting it needs the reviewed dialog each time.
    StartableWithReview {
        /// How long the cold start is expected to take, when it was measured.
        startup_seconds: Option<u64>,
    },
    /// Nothing this build can do will make this provider answer.
    Unavailable,
}

impl Availability {
    /// True when using this candidate would need an owner decision first.
    pub fn needs_review(self) -> bool {
        matches!(self, Availability::StartableWithReview { .. })
    }
}

/// What is known about fitting this model's weights and working memory on this machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResourceFit {
    /// A known requirement against a known available amount, and it fits.
    Fits,
    /// Known to be too large for what is available now.
    Exceeds {
        needed_bytes: u64,
        available_bytes: u64,
    },
    /// Nobody measured it. Not a refusal, and not an assurance either.
    Unknown,
}

/// Verified task-specific quality, and where it came from.
///
/// Two kinds of evidence are kept apart on purpose: a standardized benchmark result (Phase 45) and a
/// person's sustained practical judgement. Both are legitimate; only one is a measurement, and a
/// sentence that presents experience as a score is a lie about method.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskQuality {
    /// 0..=100 as the source reported it. Never invented or interpolated across sources.
    pub score: u32,
    pub source: QualitySource,
    /// Who or what said so, in bounded words — a benchmark version, or the person's own work.
    pub basis: String,
    /// How many observations the score rests on. One is allowed and is reported as one.
    pub samples: u32,
}

/// Where a quality figure came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QualitySource {
    /// A versioned, repeatable measurement with deterministic acceptance tests.
    Benchmark,
    /// Sustained firsthand use on real work.
    PracticalExperience,
}

impl QualitySource {
    pub fn code(self) -> &'static str {
        match self {
            QualitySource::Benchmark => "assignment.quality.benchmark",
            QualitySource::PracticalExperience => "assignment.quality.practical",
        }
    }
}

/// A fact that would have explained a preference but is not known.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Uncertainty {
    /// No benchmark and no practical report for this model.
    Quality,
    /// The provider's price was never recorded.
    Price,
    /// The context capacity was never configured or reported.
    Capacity,
    /// No inference has been measured on this hardware.
    Performance,
    /// The memory requirement was not measured against what is available.
    Memory,
    /// Nothing has probed whether the provider answers.
    Reachability,
    /// The remaining allowance is unknown.
    Quota,
    /// Consistency over repeated runs is unknown.
    Reliability,
    /// Whether the provider offers a reasoning control is unknown.
    ///
    /// A distinct fact from quality: a provider may document nothing about reasoning while the model is
    /// perfectly good at the work. Reporting it as a quality gap would be a different, and false,
    /// statement.
    Reasoning,
}

impl Uncertainty {
    pub fn code(self) -> &'static str {
        match self {
            Uncertainty::Quality => "assignment.unknown.quality",
            Uncertainty::Price => "assignment.unknown.price",
            Uncertainty::Capacity => "assignment.unknown.capacity",
            Uncertainty::Performance => "assignment.unknown.performance",
            Uncertainty::Memory => "assignment.unknown.memory",
            Uncertainty::Reachability => "assignment.unknown.reachability",
            Uncertainty::Quota => "assignment.unknown.quota",
            Uncertainty::Reliability => "assignment.unknown.reliability",
            Uncertainty::Reasoning => "assignment.unknown.reasoning",
        }
    }
}

/// Why a candidate was removed before any preference was considered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Exclusion {
    /// The owner switched the model or its connection off.
    Disabled,
    /// The work contains material this binding may not see.
    PrivateMaterial,
    /// The work needs an interface feature this model does not have.
    MissingCapability(Capability),
    /// The provider was probed and did not answer.
    Unreachable,
    /// Nothing this build can do makes this provider answer.
    NotStartable,
    /// Only on-device inference is allowed and this binding is elsewhere.
    NotOnDevice { locality: Locality },
    /// The remaining allowance is known to be too small, or gone.
    QuotaShort { remaining: u64, needed: u64 },
    /// The context is known to be too small for the work.
    ContextTooSmall { capacity: u64, needed: u64 },
    /// The answer would not fit the model's maximum output.
    OutputTooSmall { capacity: u64, needed: u64 },
    /// A known price is above what the owner allowed.
    TooExpensive { price_class: u8, limit: u8 },
    /// Known to exceed the memory available on this machine.
    InsufficientMemory {
        needed_bytes: u64,
        available_bytes: u64,
    },
}

impl Exclusion {
    /// The stable code a surface translates.
    pub fn code(self) -> &'static str {
        match self {
            Exclusion::Disabled => "assignment.excluded.disabled",
            Exclusion::PrivateMaterial => "assignment.excluded.private",
            Exclusion::MissingCapability(_) => "assignment.excluded.capability",
            Exclusion::Unreachable => "assignment.excluded.unreachable",
            Exclusion::NotStartable => "assignment.excluded.not_startable",
            Exclusion::NotOnDevice { .. } => "assignment.excluded.not_on_device",
            Exclusion::QuotaShort { .. } => "assignment.excluded.quota",
            Exclusion::ContextTooSmall { .. } => "assignment.excluded.context",
            Exclusion::OutputTooSmall { .. } => "assignment.excluded.output",
            Exclusion::TooExpensive { .. } => "assignment.excluded.price",
            Exclusion::InsufficientMemory { .. } => "assignment.excluded.memory",
        }
    }
}

/// One binding, with every fact this module is allowed to use.
///
/// Every optional field is honest: `None` means *not known*, and it costs the candidate a stated
/// uncertainty rather than a hidden penalty or a free pass.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Candidate {
    /// Catalogue id, the identity a route names.
    pub model_id: String,
    pub connection_id: String,
    /// The provider's own name for the model, as it must appear in a request.
    pub provider_model: String,
    /// The connection kind's label, kept for messages only — never for ranking.
    pub kind: String,
    pub enabled: bool,
    pub locality: Locality,
    pub locality_source: LocalitySource,
    /// Capabilities the owner declared.
    pub declared_capabilities: BTreeSet<Capability>,
    /// Capabilities the provider itself advertised. Different evidence, and better.
    pub advertised_capabilities: BTreeSet<Capability>,
    pub context_tokens: Option<u64>,
    pub max_output_tokens: Option<u64>,
    pub price_class: Option<u8>,
    pub quota_remaining: Option<u64>,
    /// `Some(false)` when nothing probed the provider.
    pub reachable: Option<bool>,
    pub availability: Availability,
    pub memory: ResourceFit,
    /// Measured output rate on this hardware, when a measurement exists.
    pub measured_tokens_per_second: Option<u64>,
    /// Parameter count as the provider stated it. A signal, never a verdict.
    pub parameters: Option<String>,
    /// Owner-declared specialties, matched against the responsibility's own name.
    pub specialties: BTreeSet<String>,
    /// Verified task-specific quality, when evidence exists.
    pub quality: Option<TaskQuality>,
    /// What the provider documents about reasoning control.
    pub reasoning: Support<ReasoningOptions>,
    /// Measured consistency over repeated runs, 0..=100, when it was measured.
    pub reliability: Option<u32>,
}

impl Candidate {
    /// Read what the catalogue holds for one model, and nothing else.
    ///
    /// Locality is taken from the derived evidence, so a candidate is ranked by where inference really
    /// runs; availability defaults to "unprobed" and memory to "unmeasured", because a catalogue entry
    /// does not know either.
    pub fn from_catalogue(catalog: &ModelCatalog, profile: &ModelProfile) -> Self {
        let evidence = crate::providers::model_locality(catalog, profile);
        let kind = catalog
            .connections
            .iter()
            .find(|connection| connection.id == profile.connection_id)
            .map(|connection| connection.kind.label().to_string())
            .unwrap_or_default();
        Candidate {
            model_id: profile.id.clone(),
            connection_id: profile.connection_id.clone(),
            provider_model: profile.model_id.clone(),
            kind,
            enabled: profile.enabled,
            locality: evidence.locality,
            locality_source: evidence.source,
            declared_capabilities: profile.capabilities.clone(),
            advertised_capabilities: profile
                .observed
                .as_ref()
                .map(|observed| observed.capabilities.clone())
                .unwrap_or_default(),
            context_tokens: profile.effective_context_tokens(),
            max_output_tokens: profile.max_output_tokens,
            price_class: profile.price_class,
            quota_remaining: None,
            reachable: None,
            availability: Availability::Ready,
            memory: ResourceFit::Unknown,
            measured_tokens_per_second: None,
            parameters: profile
                .observed
                .as_ref()
                .and_then(|observed| observed.parameters.clone()),
            specialties: profile.specialties.clone(),
            quality: None,
            reasoning: Support::Unknown,
            reliability: None,
        }
    }

    /// Every candidate the catalogue holds, with no probe-derived facts attached.
    pub fn all_in(catalog: &ModelCatalog) -> Vec<Candidate> {
        catalog
            .models
            .iter()
            .map(|profile| Candidate::from_catalogue(catalog, profile))
            .collect()
    }

    /// Attach what the ledger knows, in tokens.
    pub fn with_quota(mut self, remaining: Option<u64>) -> Self {
        self.quota_remaining = remaining;
        self
    }

    /// Attach what a probe observed.
    pub fn with_reachability(mut self, reachable: Option<bool>) -> Self {
        self.reachable = reachable;
        self
    }

    /// Attach the lifecycle's answer about whether this engine is running.
    pub fn with_availability(mut self, availability: Availability) -> Self {
        self.availability = availability;
        self
    }

    /// Attach the measured memory fit.
    pub fn with_memory(mut self, memory: ResourceFit) -> Self {
        self.memory = memory;
        self
    }

    /// Attach measurements taken on this hardware.
    pub fn with_measurements(
        mut self,
        tokens_per_second: Option<u64>,
        reliability: Option<u32>,
    ) -> Self {
        self.measured_tokens_per_second = tokens_per_second;
        self.reliability = reliability;
        self
    }

    /// Attach verified task-specific quality.
    pub fn with_quality(mut self, quality: TaskQuality) -> Self {
        self.quality = Some(quality);
        self
    }

    /// Attach what the provider documents about reasoning control.
    pub fn with_reasoning(mut self, reasoning: Support<ReasoningOptions>) -> Self {
        self.reasoning = reasoning;
        self
    }

    /// Every interface feature this binding can be relied on for: declared plus advertised.
    pub fn capabilities(&self) -> BTreeSet<Capability> {
        let mut capabilities = self.declared_capabilities.clone();
        capabilities.extend(self.advertised_capabilities.iter().copied());
        capabilities
    }

    /// The facts the shared evaluation uses.
    fn neutral(&self) -> CandidateFacts {
        CandidateFacts {
            model_id: self.model_id.clone(),
            connection_id: self.connection_id.clone(),
            local: self.locality.is_on_device(),
            enabled: self.enabled,
            capabilities: self.capabilities().into_iter().collect(),
            context_tokens: self.context_tokens,
            price_class: self.price_class,
            quota_remaining: self.quota_remaining,
            reachable: self.reachable,
        }
    }
}

/// The eligibility verdict for one candidate against one requirement.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// Usable. `fit` says whether every relevant fact was known.
    Eligible { fit: Fit },
    /// Removed before any preference was considered.
    Excluded(Exclusion),
}

impl Verdict {
    pub fn is_eligible(&self) -> bool {
        matches!(self, Verdict::Eligible { .. })
    }
}

/// Decide eligibility for one candidate.
///
/// The shared rules are decided by [`provider_fit::evaluate`] — one implementation of disabled,
/// privacy, capability, reachability, quota, context and price, used by the router, the executor and
/// this proposal alike. This function only adds what that evaluation cannot know: whether inference is
/// on this machine when the work says it must be, whether the engine can be started at all, whether the
/// answer has anywhere to go, and whether the model fits the machine's memory.
pub fn eligibility(candidate: &Candidate, requirement: &Requirement) -> Verdict {
    let fit = provider_fit::evaluate(&candidate.neutral(), &requirement.neutral());
    let excluded = match fit {
        Fit::Refused(refusal) => Some(match refusal {
            provider_fit::Refusal::Disabled => Exclusion::Disabled,
            provider_fit::Refusal::MissingCapability(_) => {
                let missing = requirement
                    .capabilities
                    .iter()
                    .copied()
                    .find(|capability| !candidate.capabilities().contains(capability))
                    .unwrap_or(Capability::Text);
                Exclusion::MissingCapability(missing)
            }
            provider_fit::Refusal::Privacy => Exclusion::PrivateMaterial,
            provider_fit::Refusal::Unreachable => Exclusion::Unreachable,
            provider_fit::Refusal::QuotaShort => Exclusion::QuotaShort {
                remaining: candidate.quota_remaining.unwrap_or(0),
                needed: requirement.context_tokens.max(requirement.output_tokens),
            },
            provider_fit::Refusal::ContextTooSmall => Exclusion::ContextTooSmall {
                capacity: candidate.context_tokens.unwrap_or(0),
                needed: requirement.context_tokens,
            },
            provider_fit::Refusal::TooExpensive => Exclusion::TooExpensive {
                price_class: candidate.price_class.unwrap_or(u8::MAX),
                limit: requirement.max_price_class.unwrap_or(0),
            },
        }),
        Fit::Suitable | Fit::SuitableWithUnknown(_) => None,
    };
    if let Some(exclusion) = excluded {
        return Verdict::Excluded(exclusion);
    }
    // Only on-device inference will do, and this binding is not established as such. An unknown
    // locality is not on this computer: private material may not travel on a question mark.
    if requirement.locality == LocalityNeed::OnDevice && !candidate.locality.is_on_device() {
        return Verdict::Excluded(Exclusion::NotOnDevice {
            locality: candidate.locality,
        });
    }
    if candidate.availability == Availability::Unavailable {
        return Verdict::Excluded(Exclusion::NotStartable);
    }
    // The answer has to fit somewhere. A generation limit smaller than the responsibility's own answer
    // budget is a known "no", not an unknown.
    if let Some(capacity) = candidate.max_output_tokens
        && capacity < requirement.output_tokens
    {
        return Verdict::Excluded(Exclusion::OutputTooSmall {
            capacity,
            needed: requirement.output_tokens,
        });
    }
    if let ResourceFit::Exceeds {
        needed_bytes,
        available_bytes,
    } = candidate.memory
    {
        return Verdict::Excluded(Exclusion::InsufficientMemory {
            needed_bytes,
            available_bytes,
        });
    }
    Verdict::Eligible { fit }
}

/// One contribution to a preference, in words the owner can read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reason {
    /// Stable code, translated by the surface.
    pub code: &'static str,
    /// Signed contribution. Reported as evidence of the ordering, not as a truth claim.
    pub weight: i32,
    /// A bounded, application-owned note: counts and names, never a provider body.
    pub detail: Option<String>,
}

/// How well one eligible candidate suits one responsibility.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Suitability {
    pub model_id: String,
    pub score: i32,
    pub reasons: Vec<Reason>,
    pub uncertainty: Vec<Uncertainty>,
}

/// Weigh the eligible candidates against one requirement.
///
/// Preference never overrides eligibility: this is only ever called on candidates that already passed
/// [`eligibility`]. Every contribution is recorded, so a recommendation can explain itself and a
/// reviewer can see exactly which fact moved which decision.
pub fn suitability(candidate: &Candidate, requirement: &Requirement, fit: &Fit) -> Suitability {
    let mut reasons = Vec::new();
    let mut uncertainty = Vec::new();
    let mut score = 0;

    // 1. Verified task-specific quality is the strongest evidence there is, and the only one that can
    //    say "this model is good at *this* kind of work".
    match &candidate.quality {
        Some(quality) => {
            let weight = (quality.score.min(100) as i32) * 3;
            score += weight;
            reasons.push(Reason {
                code: quality.source.code(),
                weight,
                detail: Some(quality.basis.clone()),
            });
            if quality.samples <= 1 {
                uncertainty.push(Uncertainty::Reliability);
            }
        }
        None => uncertainty.push(Uncertainty::Quality),
    }

    // 2. Confirmed interface features, weighted by what the responsibility actually leans on.
    let advertised = &candidate.advertised_capabilities;
    let declared_only: BTreeSet<Capability> = candidate
        .declared_capabilities
        .difference(advertised)
        .copied()
        .collect();
    for capability in &requirement.capabilities {
        if *capability == Capability::Text {
            continue;
        }
        if advertised.contains(capability) {
            score += 30;
            reasons.push(Reason {
                code: "assignment.reason.verified_capability",
                weight: 30,
                detail: Some(capability_code(*capability).to_string()),
            });
        } else if declared_only.contains(capability) {
            // The owner says so; the provider has not confirmed it. Honest, and weaker.
            score += 10;
            reasons.push(Reason {
                code: "assignment.reason.declared_capability",
                weight: 10,
                detail: Some(capability_code(*capability).to_string()),
            });
        }
    }

    // 3. Room to hold the work. Holding it is what matters, so fitting is worth most and extra headroom
    //    only a little: a window eight times larger than the work needs is not eight times better at it,
    //    and a rule that rewarded raw size would quietly make the largest model win every short task —
    //    which is exactly the assumption this module exists to avoid.
    if let Some(capacity) = candidate.context_tokens {
        let needed = requirement.context_tokens.max(1);
        let ratio = (capacity as f64 / needed as f64).max(1.0);
        let headroom = (((ratio - 1.0) * 5.0) as i32).min(10);
        let weight = 25 + headroom;
        score += weight;
        reasons.push(Reason {
            code: "assignment.reason.context",
            weight,
            detail: Some(format!("{capacity}/{needed}")),
        });
    } else {
        uncertainty.push(Uncertainty::Capacity);
    }

    // 4. Measured speed on this hardware.
    match candidate.measured_tokens_per_second {
        Some(rate) => {
            let weight = (rate.min(120) as i32) / 2;
            score += weight;
            reasons.push(Reason {
                code: "assignment.reason.measured_rate",
                weight,
                detail: Some(rate.to_string()),
            });
        }
        None => uncertainty.push(Uncertainty::Performance),
    }

    // 5. Cost. A cheaper known price is preferred *for this responsibility*, and an unknown price is an
    //    uncertainty rather than a free pass. There is no bonus for being expensive.
    match candidate.price_class {
        Some(price) => {
            let weight = (5_i32 - price.min(5) as i32) * 12;
            score += weight;
            reasons.push(Reason {
                code: "assignment.reason.cost",
                weight,
                detail: Some(price.to_string()),
            });
        }
        None => uncertainty.push(Uncertainty::Price),
    }

    // 6. Where inference runs. On this computer discloses least and costs no network, so it is a mild
    //    preference in general — and decisive when the work says so, which is checked as eligibility.
    if candidate.locality.is_on_device() {
        score += 20;
        reasons.push(Reason {
            code: "assignment.reason.on_device",
            weight: 20,
            detail: None,
        });
    }

    // 7. A documented reasoning control where the work would use one. Absent support is not a refusal.
    if requirement.reasoning == ReasoningNeed::Preferred {
        match &candidate.reasoning {
            Support::Available(options) if options.on || !options.efforts.is_empty() => {
                score += 25;
                reasons.push(Reason {
                    code: "assignment.reason.reasoning",
                    weight: 25,
                    detail: None,
                });
            }
            Support::Unavailable => {}
            // Unknown is reported, not assumed: a control that may exist is not evidence that it does.
            _ => uncertainty.push(Uncertainty::Reasoning),
        }
    }

    // 8. The owner's own specialty labels, matched against the responsibility's identifier.
    if candidate
        .specialties
        .contains(requirement.responsibility.code())
    {
        score += 20;
        reasons.push(Reason {
            code: "assignment.reason.specialty",
            weight: 20,
            detail: Some(requirement.responsibility.code().to_string()),
        });
    }

    // 9. Measured consistency.
    match candidate.reliability {
        Some(percent) => {
            let weight = (percent.min(100) as i32) / 4;
            score += weight;
            reasons.push(Reason {
                code: "assignment.reason.reliability",
                weight,
                detail: Some(percent.to_string()),
            });
        }
        None => uncertainty.push(Uncertainty::Reliability),
    }

    // 10. Costs of getting started, and of facts nobody established.
    match candidate.availability {
        Availability::Ready => {}
        Availability::StartableAuthorized => {
            score -= 5;
            reasons.push(Reason {
                code: "assignment.reason.engine_stopped",
                weight: -5,
                detail: None,
            });
        }
        Availability::StartableWithReview { startup_seconds } => {
            let penalty = 15 + (startup_seconds.unwrap_or(0).min(120) as i32 / 10);
            score -= penalty;
            reasons.push(Reason {
                code: "assignment.reason.needs_review",
                weight: -penalty,
                detail: startup_seconds.map(|seconds| seconds.to_string()),
            });
        }
        Availability::Unavailable => {}
    }
    match candidate.memory {
        ResourceFit::Fits => {
            score += 10;
            reasons.push(Reason {
                code: "assignment.reason.memory_fits",
                weight: 10,
                detail: None,
            });
        }
        ResourceFit::Exceeds { .. } => {}
        ResourceFit::Unknown => uncertainty.push(Uncertainty::Memory),
    }
    match candidate.reachable {
        Some(true) => {}
        Some(false) => {}
        None => uncertainty.push(Uncertainty::Reachability),
    }
    if candidate.quota_remaining.is_none() {
        uncertainty.push(Uncertainty::Quota);
    }
    // A fact the shared evaluation called unknown is a fact this explanation must not hide.
    for unknown in fit.unknowns() {
        let mapped = match unknown {
            provider_fit::Unknown::Context => Uncertainty::Capacity,
            provider_fit::Unknown::Quota => Uncertainty::Quota,
            provider_fit::Unknown::Price => Uncertainty::Price,
            provider_fit::Unknown::Reachability => Uncertainty::Reachability,
        };
        uncertainty.push(mapped);
    }
    uncertainty.sort();
    uncertainty.dedup();

    Suitability {
        model_id: candidate.model_id.clone(),
        score,
        reasons,
        uncertainty,
    }
}

fn capability_code(capability: Capability) -> &'static str {
    match capability {
        Capability::Text => "text",
        Capability::Coding => "coding",
        Capability::Reasoning => "reasoning",
        Capability::Translation => "translation",
        Capability::ToolCalling => "tool_calling",
        Capability::ImageInput => "image_input",
        Capability::ImageOutput => "image_output",
        Capability::AudioInput => "audio_input",
        Capability::AudioOutput => "audio_output",
        Capability::Embeddings => "embeddings",
        Capability::StructuredOutput => "structured_output",
    }
}

/// The generation configuration a proposal would use for one assignment.
///
/// Only what the provider documents appears here. A reasoning setting is proposed when the provider
/// lists one, and never invented for a model whose control is unknown or unavailable.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GenerationChoice {
    /// A setting the provider actually supports.
    pub reasoning: Option<ReasoningSetting>,
    /// Working context to request, within the model's effective capacity.
    pub context_tokens: Option<u64>,
    /// Answer budget.
    pub max_output_tokens: Option<u64>,
}

/// One proposed assignment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Selection {
    pub model_id: String,
    pub connection_id: String,
    pub provider_model: String,
    pub locality: Locality,
    pub locality_source: LocalitySource,
    pub availability: Availability,
    pub generation: GenerationChoice,
    pub score: i32,
    pub reasons: Vec<Reason>,
    pub uncertainty: Vec<Uncertainty>,
}

impl Selection {
    /// True when using this binding would first need an owner decision (a reviewed start).
    pub fn needs_review(&self) -> bool {
        self.availability.needs_review()
    }
}

/// One responsibility, and what the proposal would put on it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Assignment {
    pub requirement: Requirement,
    /// The proposed binding, or `None` when nothing eligible exists.
    pub chosen: Option<Selection>,
    /// Ordered eligible alternatives, so a reviewer can choose differently without a second proposal.
    pub alternatives: Vec<Selection>,
    /// True when the owner locked this responsibility, so this assignment is theirs, not the proposal's.
    pub locked: bool,
    /// Set when a locked binding is no longer eligible: it is kept because the owner locked it, and the
    /// reason it would now be excluded is stated rather than hidden.
    pub locked_but_excluded: Option<Exclusion>,
}

/// A responsibility nothing eligible can serve, with the distinct reasons why.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unassigned {
    pub requirement: Requirement,
    /// One entry per distinct reason, so "no model has vision here" and "your quota is gone" are not
    /// collapsed into one word.
    pub reasons: Vec<Exclusion>,
}

/// A proposed assignment of the available models to the owner's responsibilities.
///
/// This is data. Applying it is a separate, reviewed step; [`Proposal::routes`] says what applying it
/// would record, and nothing in this module writes it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Proposal {
    /// When the proposal was made, so a stale one is recognisable.
    pub created_at: i64,
    pub assignments: Vec<Assignment>,
    pub unassigned: Vec<Unassigned>,
}

impl Proposal {
    /// True when the proposal holds nothing at all.
    pub fn is_empty(&self) -> bool {
        self.assignments.is_empty() && self.unassigned.is_empty()
    }

    /// Every responsibility this proposal puts on a model.
    pub fn assigned(&self) -> impl Iterator<Item = &Assignment> {
        self.assignments
            .iter()
            .filter(|assignment| assignment.chosen.is_some() || assignment.locked)
    }

    /// How many responsibilities each model would serve.
    ///
    /// Several responsibilities on one model is the normal shape on modest hardware, and a surface
    /// says so in those words rather than pretending one model per role is required.
    pub fn shared_models(&self) -> Vec<(String, usize)> {
        let mut counts: BTreeMap<String, usize> = BTreeMap::new();
        for assignment in &self.assignments {
            if let Some(chosen) = &assignment.chosen {
                *counts.entry(chosen.model_id.clone()).or_default() += 1;
            }
        }
        counts.into_iter().collect()
    }

    /// The routes that would record this proposal, for the existing catalogue store.
    ///
    /// Each assigned responsibility becomes an ordinary [`RoutingPreference`] keyed by the
    /// responsibility's own task identifier, with the proposal's choice first and its eligible
    /// alternatives after it. A locked responsibility keeps the owner's flags and order; the proposal
    /// does not rewrite what the owner pinned.
    pub fn routes(&self) -> Vec<RoutingPreference> {
        self.assignments
            .iter()
            .filter_map(|assignment| {
                let mut model_ids = Vec::new();
                if let Some(chosen) = &assignment.chosen {
                    model_ids.push(chosen.model_id.clone());
                }
                for alternative in &assignment.alternatives {
                    if !model_ids.contains(&alternative.model_id) {
                        model_ids.push(alternative.model_id.clone());
                    }
                }
                if model_ids.is_empty() {
                    return None;
                }
                Some(RoutingPreference {
                    task: assignment.requirement.responsibility.code().to_string(),
                    model_ids,
                    locked: assignment.locked,
                    reasoning: assignment
                        .chosen
                        .as_ref()
                        .and_then(|chosen| chosen.generation.reasoning.clone()),
                    ..RoutingPreference::default()
                })
            })
            .collect()
    }

    /// The responsibility the proposal put on `model_id`, for explaining a shared model.
    pub fn responsibilities_of(&self, model_id: &str) -> Vec<Responsibility> {
        self.assignments
            .iter()
            .filter(|assignment| {
                assignment
                    .chosen
                    .as_ref()
                    .is_some_and(|chosen| chosen.model_id == model_id)
            })
            .map(|assignment| assignment.requirement.responsibility)
            .collect()
    }
}

/// The owner's own decision for one responsibility, which a proposal must not revisit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LockedChoice {
    pub responsibility: Responsibility,
    pub model_id: String,
}

/// Read the locks the catalogue already holds.
///
/// A locked route is the existing way to say "this is mine": the proposal honours its first model and
/// leaves its flags alone. A locked route naming a model that no longer exists is still a lock — it just
/// has nothing to hold, which [`lock_requests`] reports rather than silently dropping.
pub fn locks_in(catalog: &ModelCatalog) -> Vec<LockedChoice> {
    catalog
        .routes
        .iter()
        .filter(|route| route.locked)
        .filter_map(|route| {
            let responsibility = Responsibility::from_code(&route.task)?;
            let model_id = route.model_ids.first()?.clone();
            Some(LockedChoice {
                responsibility,
                model_id,
            })
        })
        .collect()
}

/// Propose an assignment of `candidates` to `responsibilities`, honouring `locks`.
///
/// The catalogue is taken by shared reference: this function cannot change a setting, start a process or
/// spend anything. A locked responsibility is copied through with the owner's model; everything else is
/// decided from eligibility and then suitability. The result is deterministic for a given input.
pub fn propose(
    candidates: &[Candidate],
    responsibilities: &[Responsibility],
    locks: &[LockedChoice],
    now: i64,
) -> Proposal {
    propose_with(
        candidates,
        responsibilities,
        locks,
        now,
        &|responsibility| responsibility.requirement(),
    )
}

/// The same proposal, with a caller-supplied requirement per responsibility.
///
/// This is how a project narrows a responsibility (`Requirement::private`, a tighter price ceiling,
/// a larger context for one specific job) without a second engine: the same eligibility and suitability
/// contracts decide it.
pub fn propose_with(
    candidates: &[Candidate],
    responsibilities: &[Responsibility],
    locks: &[LockedChoice],
    now: i64,
    requirement_of: &dyn Fn(Responsibility) -> Requirement,
) -> Proposal {
    let mut proposal = Proposal {
        created_at: now,
        assignments: Vec::new(),
        unassigned: Vec::new(),
    };
    for responsibility in responsibilities {
        let requirement = requirement_of(*responsibility);
        // Eligibility first, for every candidate, before any two of them are compared.
        let mut excluded: Vec<Exclusion> = Vec::new();
        let mut ranked: Vec<(Candidate, Fit, Suitability)> = Vec::new();
        for candidate in candidates {
            match eligibility(candidate, &requirement) {
                Verdict::Eligible { fit } => {
                    let score = suitability(candidate, &requirement, &fit);
                    ranked.push((candidate.clone(), fit, score));
                }
                Verdict::Excluded(exclusion) => excluded.push(exclusion),
            }
        }
        // Deterministic order: best score first, then the least disclosure, then the cheaper known
        // price, then the catalogue id. The last key is what makes two otherwise identical providers
        // arrive in a stable order — and it is an id, never a brand weight.
        ranked.sort_by(|left, right| {
            let key = |item: &(Candidate, Fit, Suitability)| {
                (
                    std::cmp::Reverse(item.2.score),
                    !item.0.locality.is_on_device(),
                    item.0.price_class.is_none(),
                    item.0.price_class.unwrap_or(u8::MAX),
                    item.0.model_id.clone(),
                )
            };
            key(left).cmp(&key(right))
        });
        let mut ranked: Vec<Selection> = ranked
            .iter()
            .map(|(candidate, _fit, score)| selection_of(candidate, &requirement, score))
            .collect();

        // The owner's lock is an input, not something to re-litigate: the locked binding is kept, and
        // if it is no longer eligible the reason is stated rather than used to overwrite the decision.
        if let Some(lock) = locks
            .iter()
            .find(|lock| lock.responsibility == *responsibility)
        {
            let locked_candidate = candidates
                .iter()
                .find(|candidate| candidate.model_id == lock.model_id);
            let (chosen, locked_but_excluded) = match locked_candidate {
                Some(candidate) => {
                    let verdict = eligibility(candidate, &requirement);
                    let exclusion = match &verdict {
                        Verdict::Excluded(exclusion) => Some(*exclusion),
                        Verdict::Eligible { .. } => None,
                    };
                    let score = match verdict {
                        Verdict::Eligible { ref fit } => suitability(candidate, &requirement, fit),
                        // A binding the owner pinned and the facts no longer accept keeps its place and
                        // is not given a preference score it did not earn.
                        Verdict::Excluded(_) => Suitability {
                            model_id: candidate.model_id.clone(),
                            score: 0,
                            reasons: Vec::new(),
                            uncertainty: Vec::new(),
                        },
                    };
                    (
                        Some(selection_of(candidate, &requirement, &score)),
                        exclusion,
                    )
                }
                // The lock names a model the catalogue no longer holds. Nothing is invented to replace
                // it; the responsibility is reported as held by a binding that is not there.
                None => (None, Some(Exclusion::Disabled)),
            };
            ranked.retain(|selection| selection.model_id != lock.model_id);
            ranked.truncate(MAX_ALTERNATIVES);
            proposal.assignments.push(Assignment {
                requirement,
                chosen,
                alternatives: ranked,
                locked: true,
                locked_but_excluded,
            });
            continue;
        }

        let Some(chosen) = ranked.first().cloned() else {
            excluded.sort_by_key(|exclusion| exclusion.code());
            excluded.dedup();
            proposal.unassigned.push(Unassigned {
                requirement,
                reasons: excluded,
            });
            continue;
        };
        let alternatives = ranked.into_iter().skip(1).take(MAX_ALTERNATIVES).collect();
        proposal.assignments.push(Assignment {
            requirement,
            chosen: Some(chosen),
            alternatives,
            locked: false,
            locked_but_excluded: None,
        });
    }
    proposal
}

/// How many eligible alternatives a proposal lists beside its choice.
const MAX_ALTERNATIVES: usize = 3;

fn selection_of(
    candidate: &Candidate,
    requirement: &Requirement,
    score: &Suitability,
) -> Selection {
    Selection {
        model_id: candidate.model_id.clone(),
        connection_id: candidate.connection_id.clone(),
        provider_model: candidate.provider_model.clone(),
        locality: candidate.locality,
        locality_source: candidate.locality_source,
        availability: candidate.availability,
        generation: generation_choice(candidate, requirement),
        score: score.score,
        reasons: score.reasons.clone(),
        uncertainty: score.uncertainty.clone(),
    }
}

/// Choose the generation configuration for one assignment, from documented provider capabilities.
fn generation_choice(candidate: &Candidate, requirement: &Requirement) -> GenerationChoice {
    // Ask for room to work in, not for the model's whole window: a large window costs memory and time on
    // a modest machine, and the work only needs what the responsibility stated (or the preferred working
    // context, whichever is larger) up to whatever the model actually offers.
    let wanted_context = requirement
        .context_tokens
        .max(crate::generation::PREFERRED_WORKING_CONTEXT);
    let context_tokens = candidate
        .context_tokens
        .map(|capacity| capacity.min(wanted_context));
    let max_output_tokens = Some(match candidate.max_output_tokens {
        Some(limit) => limit.min(requirement.output_tokens),
        None => requirement.output_tokens,
    });
    // A reasoning control is proposed only where the provider documented one, and only for the
    // responsibilities that would use it. Where reasoning is merely not needed, an explicit "off" is
    // still a setting the provider must support, so an undocumented control proposes nothing at all.
    let reasoning = match (&candidate.reasoning, requirement.reasoning) {
        (Support::Available(options), ReasoningNeed::Preferred) => preferred_reasoning(options),
        (Support::Available(options), ReasoningNeed::Indifferent) if options.off => {
            Some(ReasoningSetting::Off)
        }
        _ => None,
    };
    GenerationChoice {
        reasoning,
        context_tokens,
        max_output_tokens,
    }
}

/// The reasoning level to propose where the provider lists one.
///
/// The highest documented effort is proposed for work that benefits from reasoning, because that is what
/// the responsibility asks for; a budget is preferred over an effort name only when no effort is listed.
/// Nothing is fabricated for a provider that documents neither.
fn preferred_reasoning(options: &ReasoningOptions) -> Option<ReasoningSetting> {
    if options.efforts.len() > 1
        && let Some(highest) = options.efforts.last()
    {
        return Some(ReasoningSetting::Effort(highest.clone()));
    }
    if let Some(default) = &options.default {
        return Some(match default {
            crate::generation::ReasoningControl::Off => ReasoningSetting::Off,
            crate::generation::ReasoningControl::On => ReasoningSetting::On,
            crate::generation::ReasoningControl::Effort(effort) => {
                ReasoningSetting::Effort(effort.clone())
            }
            crate::generation::ReasoningControl::Budget(budget) => {
                ReasoningSetting::Budget(*budget)
            }
        });
    }
    if options.on {
        return Some(ReasoningSetting::On);
    }
    if let Some(effort) = options.efforts.first() {
        return Some(ReasoningSetting::Effort(effort.clone()));
    }
    None
}
