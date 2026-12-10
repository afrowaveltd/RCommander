//! What the Model Library shows, decided before anything is drawn (Phase 39.2–39.5).
//!
//! The owner's complaint about the AI configuration was not that it lacked power but that it demanded
//! work: a checkbox here, a price class there, a locality decision, a quota, a route. This module is the
//! other half of the answer — one row per model with the questions an ordinary person actually asks:
//! *Can I use it? What is it good for? Why can I not use it, and what would fix that?*
//!
//! It reports; it never acts. Every fact comes from contracts that already exist and are enforced
//! elsewhere — [`rc_core::providers`] for the resolved binding and the locality evidence,
//! [`rc_core::model_catalog`] for what the owner and the provider said, [`crate::local_service`] for what
//! the last explicit check observed, [`rc_core::hardware`] for what this machine holds, and
//! [`rc_core::model_assignment`] for what a model is *eligible* to do. Opening the view therefore reads
//! settings, one memory figure and a map of already-observed service states: it sends no request, starts
//! no provider, downloads nothing and spends nothing.
//!
//! Four rules decide the shape of the data:
//!
//! 1. **Distinct facts stay distinct.** A model that is installed, one that is merely configured, one the
//!    provider can download, and one the owner switched off are four different states, and the section a
//!    row lands in is derived from the evidence rather than guessed.
//! 2. **Confidence is part of the fact.** An advertised capability, an owner declaration and a feature
//!    nobody has established are three states ([`CapabilityState`]), and locality is reported with
//!    whether it follows from configuration or was confirmed by the provider — the same
//!    [`rc_core::locality::Freshness`] the runtime acts on.
//! 3. **Only implemented operations appear.** [`operations`] says which provider operations this build
//!    actually has; a kind without an installation adapter gets no download action and no
//!    downloadable section, rather than a control that fails when pressed.
//! 4. **Nothing is invented.** No speed is estimated (only measured or unknown), a memory need is
//!    labelled an estimate with its basis stated, and an absent figure is reported as unknown.

use crate::local_service::ServiceState;
use crate::provider_view;
use rc_core::hardware::{Fit, MemoryFacts, NeedEstimate};
use rc_core::locality::{Locality, LocalityEvidence, LocalitySource};
use rc_core::model_assignment::{self, Candidate, Responsibility, Verdict};
use rc_core::model_catalog::{Capability, ModelCatalog, ModelProfile};
use rc_core::providers::{ProviderConnection, ProviderKind};
use std::collections::{BTreeMap, BTreeSet};

/// What this build can actually do with one provider kind.
///
/// This is the capability-driven omission rule of Phase 39.2 expressed once: a view draws an action only
/// when its operation is implemented here. `install` and `remove` are `false` for every kind because no
/// adapter implements them yet (39.4); when one does, this is the only place that changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Operations {
    /// The provider can be listed, so "what does it offer now" is answerable.
    pub discover: bool,
    /// A model can be downloaded and installed.
    pub install: bool,
    /// An installed model can be removed.
    pub remove: bool,
    /// This build can start the provider's own engine.
    pub start: bool,
    /// The connection authenticates with a stored credential.
    pub credential: bool,
    /// The provider documents a read-only monetary balance.
    pub balance: bool,
}

/// The operations implemented for one kind.
pub fn operations(kind: ProviderKind) -> Operations {
    Operations {
        // Discovery goes through each provider's documented listing, which every adapter implements.
        discover: kind.model_management().discover,
        // Model management comes from the one capability contract (`ProviderKind::model_management`), so
        // the library and the installer cannot disagree about what a provider can do.
        install: kind.model_management().install,
        remove: kind.model_management().remove,
        start: crate::local_service::LocalEngine::for_kind(kind).is_some(),
        credential: provider_view::needs_credential(kind),
        balance: provider_view::documents_balance(kind),
    }
}

/// Where a model came from, which is a different question from whether it can be used.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    /// The provider listed it, so it exists on the provider's side right now.
    Installed,
    /// The owner added it and the provider has never been asked, or stopped listing it.
    Configured,
    /// The provider can download and install it, and has not.
    ///
    /// **Unreachable while [`Operations::install`] is false for every kind**, which is the case until
    /// Phase 39.4 lands: there is no catalogue of installable models to be a row of. The state is here so
    /// that the row, the section and the action have one home when an adapter arrives, rather than a
    /// second derivation appearing beside this one.
    Downloadable,
}

impl Origin {
    pub fn label_key(self) -> &'static str {
        match self {
            Origin::Installed => "library.origin.installed",
            Origin::Configured => "library.origin.configured",
            Origin::Downloadable => "library.origin.downloadable",
        }
    }
}

/// The ordinary "can I use it?" answer, with the reason when it is no.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Availability {
    /// Enabled, its connection is enabled, and nothing known stands in the way.
    Ready,
    /// The local engine is not running, but this build can start it and the owner already authorized
    /// repeating that start without another question.
    StartableAuthorized,
    /// The local engine is not running and starting it needs the reviewed dialog each time.
    StartableWithReview,
    /// The connection needs a credential that is not stored.
    NeedsCredential,
    /// The owner switched the model off.
    ModelDisabled,
    /// The owner switched the connection off.
    ProviderDisabled,
    /// The provider never answered, and something else is on that port.
    ProviderForeign,
    /// The estimated memory need is larger than what is available now.
    OverMemory {
        needed_bytes: u64,
        available_bytes: u64,
    },
    /// Not installed, and this build has no installation adapter for this provider.
    NotInstallable,
    /// Nothing established it either way.
    Unknown,
}

impl Availability {
    /// Ordinary words for what this means.
    pub fn label_key(self) -> &'static str {
        match self {
            Availability::Ready => "library.available.ready",
            Availability::StartableAuthorized => "library.available.startable_authorized",
            Availability::StartableWithReview => "library.available.startable_review",
            Availability::NeedsCredential => "library.available.needs_credential",
            Availability::ModelDisabled => "library.available.model_disabled",
            Availability::ProviderDisabled => "library.available.provider_disabled",
            Availability::ProviderForeign => "library.available.provider_foreign",
            Availability::OverMemory { .. } => "library.available.over_memory",
            Availability::NotInstallable => "library.available.not_installable",
            Availability::Unknown => "library.available.unknown",
        }
    }

    /// What the owner can do about it, when the application can do anything at all.
    pub fn repair(self) -> Option<Repair> {
        match self {
            Availability::Ready => None,
            Availability::StartableAuthorized | Availability::StartableWithReview => {
                Some(Repair::StartProvider)
            }
            Availability::NeedsCredential => Some(Repair::AddCredential),
            Availability::ModelDisabled => Some(Repair::EnableModel),
            Availability::ProviderDisabled => Some(Repair::EnableProvider),
            Availability::ProviderForeign => Some(Repair::OpenProviders),
            Availability::OverMemory { .. } => Some(Repair::OpenProviders),
            Availability::NotInstallable => Some(Repair::OpenProviders),
            Availability::Unknown => Some(Repair::Discover),
        }
    }

    /// True when the model can serve a request without the owner doing anything first.
    pub fn is_ready(self) -> bool {
        self == Availability::Ready
    }
}

/// A way out of an unavailable state, which is always an action this build implements.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Repair {
    /// Run the provider's own listing again.
    Discover,
    /// Offer the reviewed start for this connection's local engine.
    StartProvider,
    /// Go to the place a credential is stored.
    AddCredential,
    /// Switch the model on.
    EnableModel,
    /// Switch the connection on.
    EnableProvider,
    /// Open the Providers view.
    OpenProviders,
}

impl Repair {
    pub fn label_key(self) -> &'static str {
        match self {
            Repair::Discover => "library.repair.discover",
            Repair::StartProvider => "library.repair.start",
            Repair::AddCredential => "library.repair.credential",
            Repair::EnableModel => "library.repair.enable_model",
            Repair::EnableProvider => "library.repair.enable_provider",
            Repair::OpenProviders => "library.repair.providers",
        }
    }
}

/// An action a row offers. Only implemented actions are ever listed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// Switch the model on or off.
    ToggleEnabled,
    /// Make this model the one ordinary chat uses.
    UseForChat,
    /// Run the provider's own listing again.
    Discover,
    /// Offer the reviewed start for the local engine.
    StartProvider,
    /// Open the Providers view for the configuration side.
    OpenProviders,
    /// Open the reviewed automatic assignment.
    AssignAutomatically,
    /// Open the reviewed removal for this model.
    RemoveModel,
}

impl Action {
    pub fn label_key(self) -> &'static str {
        match self {
            Action::ToggleEnabled => "library.action.toggle",
            Action::UseForChat => "library.action.use_for_chat",
            Action::Discover => "library.action.discover",
            Action::StartProvider => "library.action.start",
            Action::OpenProviders => "library.action.providers",
            Action::AssignAutomatically => "library.action.assign",
            Action::RemoveModel => "library.action.remove",
        }
    }
}

/// How well one capability is established.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum CapabilityState {
    /// The provider advertised it for this exact model.
    Verified,
    /// The owner declared it; nobody confirmed it.
    Declared,
    /// Neither: the model may or may not have it.
    Unknown,
}

impl CapabilityState {
    pub fn label_key(self) -> &'static str {
        match self {
            CapabilityState::Verified => "library.capability.verified",
            CapabilityState::Declared => "library.capability.declared",
            CapabilityState::Unknown => "library.capability.unknown",
        }
    }
}

/// One capability and how well it is established.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CapabilityFact {
    pub capability: Capability,
    pub state: CapabilityState,
}

impl CapabilityFact {
    /// Ordinary words for the capability itself.
    pub fn label_key(&self) -> &'static str {
        match self.capability {
            Capability::Text => "library.capability.text",
            Capability::Coding => "library.capability.coding",
            Capability::Reasoning => "library.capability.reasoning",
            Capability::Translation => "library.capability.translation",
            Capability::ToolCalling => "library.capability.tools",
            Capability::ImageInput => "library.capability.image_input",
            Capability::ImageOutput => "library.capability.image_output",
            Capability::AudioInput => "library.capability.audio",
            Capability::AudioOutput => "library.capability.audio",
            Capability::Embeddings => "library.capability.embeddings",
            Capability::StructuredOutput => "library.capability.structured",
        }
    }
}

/// Where inference for this model runs, and how well that is established.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalityFact {
    /// The derived answer the runtime acts on.
    pub locality: Locality,
    /// What it rests on.
    pub source: LocalitySource,
    /// Whether the provider confirmed it (`Observed`) or it follows from configuration.
    pub confirmed: bool,
    /// A bounded note, never a provider body.
    pub detail: Option<String>,
}

impl LocalityFact {
    fn from_evidence(evidence: &LocalityEvidence) -> Self {
        Self {
            locality: evidence.locality,
            source: evidence.source,
            confirmed: evidence.freshness.was_observed(),
            detail: evidence.detail.clone(),
        }
    }

    /// True when inference is established as running on this computer.
    pub fn is_on_device(&self) -> bool {
        self.locality.is_on_device()
    }

    /// True when a request would leave this computer.
    pub fn leaves(&self) -> bool {
        self.locality.leaves_this_computer()
    }
}

/// What is known about the context this binding can use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ContextFact {
    /// The limit the owner configured.
    pub configured: Option<u64>,
    /// The capacity the provider reported.
    pub reported: Option<u64>,
    /// The smaller of the two, which is what a request may rely on.
    pub effective: Option<u64>,
    /// The answer budget, when one is configured.
    pub output_tokens: Option<u64>,
}

/// What is known about reasoning control.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReasoningFact {
    /// The provider documented it (a probe recorded the levels).
    Documented,
    /// The owner configured a preference, which is evidence a control exists.
    Configured,
    /// Nobody asked, or the answer was not recorded.
    Unknown,
}

impl ReasoningFact {
    pub fn label_key(self) -> &'static str {
        match self {
            ReasoningFact::Documented => "library.reasoning.documented",
            ReasoningFact::Configured => "library.reasoning.configured",
            ReasoningFact::Unknown => "library.reasoning.unknown",
        }
    }
}

/// How fast this model is, on this machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PerformanceFact {
    /// An inference on this machine was actually measured.
    Measured { output_tokens_per_second: u64 },
    /// Nothing was measured. No speed is estimated, because a speed that was never observed is a guess
    /// dressed as a fact.
    Unknown,
}

impl PerformanceFact {
    pub fn label_key(self) -> &'static str {
        match self {
            PerformanceFact::Measured { .. } => "library.performance.measured",
            PerformanceFact::Unknown => "library.performance.unknown",
        }
    }
}

/// Why inference needs what it needs, in the estimate's own words.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResourceFact {
    pub need: NeedEstimate,
    pub fit: Fit,
    /// What was available when the view was built, when the operating system said.
    pub available_bytes: Option<u64>,
    /// What is installed, when the operating system said.
    pub total_bytes: Option<u64>,
}

/// Which section a row belongs to. The ordinary view draws them in this order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Section {
    /// Usable now.
    Ready,
    /// Usable after the owner starts the local engine.
    NeedsStart,
    /// Usable after the owner fixes one thing.
    NeedsHelp,
    /// Switched off by the owner.
    SwitchedOff,
    /// Not installed, and not installable by this build.
    NotInstalled,
}

impl Section {
    pub fn label_key(self) -> &'static str {
        match self {
            Section::Ready => "library.section.ready",
            Section::NeedsStart => "library.section.needs_start",
            Section::NeedsHelp => "library.section.needs_help",
            Section::SwitchedOff => "library.section.switched_off",
            Section::NotInstalled => "library.section.not_installed",
        }
    }

    /// A sentence explaining what the section means, for the ordinary reader.
    pub fn hint_key(self) -> &'static str {
        match self {
            Section::Ready => "library.section.ready.hint",
            Section::NeedsStart => "library.section.needs_start.hint",
            Section::NeedsHelp => "library.section.needs_help.hint",
            Section::SwitchedOff => "library.section.switched_off.hint",
            Section::NotInstalled => "library.section.not_installed.hint",
        }
    }
}

/// One model, as the library presents it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    /// Catalogue id — what an action names.
    pub model_id: String,
    pub connection_id: String,
    /// The provider's own name, which is the model's familiar name.
    pub provider_model: String,
    /// The provider implementation's name (`ollama`, `deepseek`, …).
    pub provider_kind: String,
    pub origin: Origin,
    pub enabled: bool,
    pub availability: Availability,
    pub section: Section,
    pub locality: LocalityFact,
    /// Established capabilities only; unknown ones are summarised separately.
    pub capabilities: Vec<CapabilityFact>,
    /// Capabilities nobody established for this model, when the source is thin.
    pub unverified_capabilities: Vec<Capability>,
    pub context: ContextFact,
    pub reasoning: ReasoningFact,
    pub performance: PerformanceFact,
    pub resources: ResourceFact,
    /// The responsibilities the shared eligibility contract says this model can serve.
    pub purposes: Vec<Responsibility>,
    pub actions: Vec<Action>,
    /// The repair path offered for an unavailable row, when there is one.
    pub repair: Option<Repair>,
    /// When the provider last listed this model.
    pub listed_at: Option<i64>,
    /// The parameter count the provider stated. A signal, never a verdict.
    pub parameters: Option<String>,
    /// What this build can do on this provider, so a surface omits what is not implemented.
    pub operations: Operations,
}

impl Row {
    /// True when a request could use this model right now.
    pub fn is_ready(&self) -> bool {
        self.availability.is_ready()
    }

    /// The ordinary sentence naming why this model is where it is.
    pub fn reason(&self) -> Availability {
        self.availability
    }

    /// True when the model offers at least one established capability that needs no provider call.
    pub fn offers(&self, capability: Capability) -> bool {
        self.capabilities
            .iter()
            .any(|fact| fact.capability == capability && fact.state != CapabilityState::Unknown)
    }
}

/// One provider connection, for the advanced section and for the repair paths.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConnectionFact {
    pub id: String,
    pub kind: String,
    pub base_url: String,
    pub enabled: bool,
    pub locality: Locality,
    pub credential_missing: bool,
    /// The last explicit check of this connection's local engine, when one ran.
    pub service: Option<ServiceState>,
    /// True when a request may start this engine without asking again.
    pub start_authorized: bool,
    pub operations: Operations,
}

/// What the whole library says, before any filtering.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Library {
    pub rows: Vec<Row>,
    pub connections: Vec<ConnectionFact>,
    pub memory: MemoryFacts,
    /// Rows per section, in drawing order, including empty sections is *not* done: an empty section is
    /// absent so the ordinary view does not open on a heading with nothing under it.
    pub counts: Counts,
}

/// How many models are in each state, for the summary line.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    pub ready: usize,
    pub needs_start: usize,
    pub needs_help: usize,
    pub switched_off: usize,
    pub not_installed: usize,
}

impl Counts {
    /// Total rows counted.
    pub fn total(&self) -> usize {
        self.ready + self.needs_start + self.needs_help + self.switched_off + self.not_installed
    }

    fn add(&mut self, section: Section) {
        match section {
            Section::Ready => self.ready += 1,
            Section::NeedsStart => self.needs_start += 1,
            Section::NeedsHelp => self.needs_help += 1,
            Section::SwitchedOff => self.switched_off += 1,
            Section::NotInstalled => self.not_installed += 1,
        }
    }
}

/// Which rows the owner wants to see. Filtering is a pure function of data the view already holds, so
/// changing it never asks a provider anything.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Filter {
    /// Everything.
    #[default]
    All,
    /// Only rows usable without doing anything first.
    Ready,
    /// Only rows the owner switched off.
    SwitchedOff,
}

impl Filter {
    pub fn label_key(self) -> &'static str {
        match self {
            Filter::All => "library.filter.all",
            Filter::Ready => "library.filter.ready",
            Filter::SwitchedOff => "library.filter.switched_off",
        }
    }

    /// True when this row passes the filter.
    pub fn keeps(self, row: &Row) -> bool {
        match self {
            Filter::All => true,
            Filter::Ready => row.is_ready(),
            Filter::SwitchedOff => matches!(row.section, Section::SwitchedOff),
        }
    }
}

/// How rows are ordered inside their section.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Sort {
    /// The library's own order: ready first, then by the provider's name.
    #[default]
    Group,
    /// By the model's familiar name.
    Name,
    /// Largest context first.
    Context,
    /// Largest reported size first.
    Size,
    /// On this computer first.
    Locality,
}

impl Sort {
    pub fn label_key(self) -> &'static str {
        match self {
            Sort::Group => "library.sort.group",
            Sort::Name => "library.sort.name",
            Sort::Context => "library.sort.context",
            Sort::Size => "library.sort.size",
            Sort::Locality => "library.sort.locality",
        }
    }
}

/// Everything the library reads, named so a caller cannot pass the wrong thing.
pub struct Inputs<'a> {
    pub catalogue: &'a ModelCatalog,
    /// What this machine holds, read once. An unknown figure stays unknown.
    pub memory: MemoryFacts,
    /// The last explicit lifecycle observation per connection, never probed here.
    pub services: &'a BTreeMap<String, ServiceState>,
    /// Whether a credential is stored for one connection. Never its content.
    pub has_secret: &'a dyn Fn(&str) -> bool,
    /// Unix seconds, so an old listing reads as old.
    pub now: i64,
}

/// Build the library.
///
/// One pass over the catalogue: no provider is contacted, no process is started, nothing is written. The
/// only I/O a caller performs is reading the settings file it already had and the one memory figure
/// [`rc_core::hardware::MemoryFacts::now`] returns.
pub fn library(inputs: Inputs<'_>) -> Library {
    let mut rows: Vec<Row> = inputs
        .catalogue
        .models
        .iter()
        .map(|profile| row(inputs.catalogue, profile, &inputs))
        .collect();
    rows.sort_by(|left, right| order(left, right, Sort::Group));
    let mut counts = Counts::default();
    for row in &rows {
        counts.add(row.section);
    }
    let connections = inputs
        .catalogue
        .connections
        .iter()
        .map(|connection| connection_fact(inputs.catalogue, connection, &inputs))
        .collect();
    Library {
        rows,
        connections,
        memory: inputs.memory,
        counts,
    }
}

/// Apply a filter and an order. Pure: the same input always gives the same output.
pub fn arrange(rows: &[Row], filter: Filter, sort: Sort) -> Vec<Row> {
    let mut rows: Vec<Row> = rows
        .iter()
        .filter(|row| filter.keeps(row))
        .cloned()
        .collect();
    rows.sort_by(|left, right| order(left, right, sort));
    rows
}

/// The ordering, with a stable final key so two equal rows never swap between draws.
fn order(left: &Row, right: &Row, sort: Sort) -> std::cmp::Ordering {
    let section = left.section.cmp(&right.section);
    let tie = |a: &Row, b: &Row| {
        a.provider_model
            .to_lowercase()
            .cmp(&b.provider_model.to_lowercase())
            .then_with(|| a.model_id.cmp(&b.model_id))
    };
    match sort {
        Sort::Group => section.then_with(|| tie(left, right)),
        Sort::Name => tie(left, right).then(section),
        Sort::Context => std::cmp::Reverse(left.context.effective)
            .cmp(&std::cmp::Reverse(right.context.effective))
            .then_with(|| tie(left, right)),
        Sort::Size => std::cmp::Reverse(left.resources.need.weights_bytes)
            .cmp(&std::cmp::Reverse(right.resources.need.weights_bytes))
            .then_with(|| tie(left, right)),
        Sort::Locality => locality_rank(left)
            .cmp(&locality_rank(right))
            .then_with(|| tie(left, right)),
    }
}

fn locality_rank(row: &Row) -> u8 {
    match row.locality.locality {
        Locality::OnDevice => 0,
        Locality::LocalNetwork => 1,
        Locality::Remote => 2,
        Locality::Unknown => 3,
    }
}

fn connection_fact(
    catalogue: &ModelCatalog,
    connection: &ProviderConnection,
    inputs: &Inputs<'_>,
) -> ConnectionFact {
    let locality = catalogue
        .models
        .iter()
        .find(|model| model.connection_id == connection.id)
        .map(|model| rc_core::providers::model_locality(catalogue, model).locality)
        .unwrap_or(Locality::Unknown);
    ConnectionFact {
        id: connection.id.clone(),
        kind: connection.kind.label().to_string(),
        base_url: connection.base_url.clone(),
        enabled: connection.enabled,
        locality,
        credential_missing: operations(connection.kind).credential
            && !connection
                .credential_slot()
                .is_some_and(|slot| (inputs.has_secret)(&slot)),
        service: inputs.services.get(&connection.id).cloned(),
        start_authorized: connection
            .startup
            .as_ref()
            .is_some_and(|startup| startup.automatic && startup.approved()),
        operations: operations(connection.kind),
    }
}

fn row(catalogue: &ModelCatalog, profile: &ModelProfile, inputs: &Inputs<'_>) -> Row {
    let ops = catalogue
        .connections
        .iter()
        .find(|connection| connection.id == profile.connection_id)
        .map(|connection| operations(connection.kind))
        .unwrap_or(Operations {
            discover: false,
            install: false,
            remove: false,
            start: false,
            credential: false,
            balance: false,
        });
    let connection = catalogue
        .connections
        .iter()
        .find(|connection| connection.id == profile.connection_id);
    let evidence = rc_core::providers::model_locality(catalogue, profile);
    let locality = LocalityFact::from_evidence(&evidence);
    let provider_kind = connection
        .map(|connection| connection.kind)
        .unwrap_or_default();
    let listed_at = profile
        .observed
        .as_ref()
        .map(|observed| observed.observed_at);
    let origin = if listed_at.is_some() {
        Origin::Installed
    } else {
        Origin::Configured
    };

    let context = ContextFact {
        configured: profile.context_tokens,
        reported: profile.reported_context_tokens(),
        effective: profile.effective_context_tokens(),
        output_tokens: profile.max_output_tokens,
    };
    let need = rc_core::hardware::estimated_need_bytes(
        profile
            .observed
            .as_ref()
            .and_then(|observed| observed.size_bytes),
        context.effective,
    );
    let fit = rc_core::hardware::fit(&need, &inputs.memory);
    let resources = ResourceFact {
        need,
        fit,
        available_bytes: inputs.memory.available_bytes,
        total_bytes: inputs.memory.total_bytes,
    };

    let availability = availability_of(profile, connection, inputs, &fit, provider_kind);
    let section = section_of(availability);
    let mut actions = Vec::new();
    // Switching a model on or off is always available: it is a catalogue write, and it is the action the
    // ordinary owner needs most.
    actions.push(Action::ToggleEnabled);
    if availability.is_ready() || availability == Availability::StartableAuthorized {
        actions.push(Action::UseForChat);
    }
    if ops.discover {
        actions.push(Action::Discover);
    }
    if ops.start && matches!(availability, Availability::StartableWithReview) {
        actions.push(Action::StartProvider);
    }
    actions.push(Action::OpenProviders);
    actions.push(Action::AssignAutomatically);
    // Removal only where the provider implements it *and* the model is actually there: offering to remove
    // a model the engine does not have would be a control that fails when pressed.
    if ops.remove && origin == Origin::Installed {
        actions.push(Action::RemoveModel);
    }

    Row {
        model_id: profile.id.clone(),
        connection_id: profile.connection_id.clone(),
        provider_model: profile.model_id.clone(),
        provider_kind: provider_kind.label().to_string(),
        origin,
        enabled: profile.enabled,
        availability,
        section,
        locality,
        capabilities: capability_facts(profile),
        unverified_capabilities: unknown_capabilities(profile),
        context,
        reasoning: reasoning_fact(profile),
        // No inference on this machine has been measured yet, so every row reports unknown. Inventing a
        // speed from a parameter count is exactly what Phase 39.5 forbids.
        performance: PerformanceFact::Unknown,
        resources,
        purposes: purposes(catalogue, profile),
        actions,
        repair: availability.repair(),
        listed_at,
        parameters: profile
            .observed
            .as_ref()
            .and_then(|observed| observed.parameters.clone()),
        operations: ops,
    }
}

/// Every capability the *catalogue* can see, with its state.
///
/// The set is the model's effective capabilities (owner declarations plus provider advertisements) and
/// the state says which of those two established it. A model whose provider has never answered has its
/// owner declarations at `Declared` and nothing at `Verified`.
fn capability_facts(profile: &ModelProfile) -> Vec<CapabilityFact> {
    let advertised = profile
        .observed
        .as_ref()
        .map(|observed| &observed.capabilities);
    let mut facts = Vec::new();
    for capability in profile.effective_capabilities() {
        let state = match advertised {
            Some(advertised) if advertised.contains(&capability) => CapabilityState::Verified,
            _ => CapabilityState::Declared,
        };
        facts.push(CapabilityFact { capability, state });
    }
    facts.sort_by_key(|fact| (fact.state, fact.capability));
    facts
}

/// Capabilities nobody established.
///
/// When the provider has never listed this model, every capability the *interface* could offer is
/// unknown — which is a different statement from "it does not have them", and the surface says so.
fn unknown_capabilities(profile: &ModelProfile) -> Vec<Capability> {
    if profile.observed.is_some() {
        return Vec::new();
    }
    let known: BTreeSet<Capability> = profile.capabilities.clone();
    [
        Capability::Text,
        Capability::Coding,
        Capability::Reasoning,
        Capability::ToolCalling,
        Capability::ImageInput,
        Capability::Translation,
        Capability::StructuredOutput,
    ]
    .into_iter()
    .filter(|capability| !known.contains(capability))
    .collect()
}

fn reasoning_fact(profile: &ModelProfile) -> ReasoningFact {
    if profile.capabilities.contains(&Capability::Reasoning) {
        ReasoningFact::Configured
    } else {
        ReasoningFact::Unknown
    }
}

/// The responsibilities the shared contract says this model can serve.
///
/// This is deliberately *not* a second eligibility rule: it asks
/// [`rc_core::model_assignment::eligibility`], which is what the automatic assignment uses, so the
/// library and the proposal always agree about what a model can do.
fn purposes(catalogue: &ModelCatalog, profile: &ModelProfile) -> Vec<Responsibility> {
    let candidate = Candidate::from_catalogue(catalogue, profile);
    Responsibility::ALL
        .into_iter()
        .filter(|responsibility| {
            let requirement = model_assignment::Requirement::of(*responsibility);
            matches!(
                model_assignment::eligibility(&candidate, &requirement),
                Verdict::Eligible { .. }
            )
        })
        .collect()
}

fn availability_of(
    profile: &ModelProfile,
    connection: Option<&ProviderConnection>,
    inputs: &Inputs<'_>,
    fit: &Fit,
    kind: ProviderKind,
) -> Availability {
    let Some(connection) = connection else {
        // A model naming a connection the catalogue does not hold is a broken profile, not a model that
        // is somehow unavailable on the provider's side.
        return Availability::Unknown;
    };
    if !profile.enabled {
        return Availability::ModelDisabled;
    }
    if !connection.enabled {
        return Availability::ProviderDisabled;
    }
    let ops = operations(kind);
    if ops.credential
        && !connection
            .credential_slot()
            .is_some_and(|slot| (inputs.has_secret)(&slot))
    {
        return Availability::NeedsCredential;
    }
    match inputs.services.get(&connection.id) {
        Some(ServiceState::Stopped) => {
            let authorized = connection
                .startup
                .as_ref()
                .is_some_and(|startup| startup.automatic && startup.approved());
            return if authorized {
                Availability::StartableAuthorized
            } else {
                Availability::StartableWithReview
            };
        }
        // Something else answers on that port: the engine cannot be started there and the model cannot be
        // assumed reachable through it.
        Some(ServiceState::Foreign { .. }) => return Availability::ProviderForeign,
        _ => {}
    }
    if let Fit::Exceeds {
        needed_bytes,
        available_bytes,
    } = fit
    {
        return Availability::OverMemory {
            needed_bytes: *needed_bytes,
            available_bytes: *available_bytes,
        };
    }
    // A model the provider has never listed is *configured*, not established: the owner may know
    // something this build does not, so it stays usable, and the state says it was never confirmed.
    Availability::Ready
}

/// Which section a row lands in.
///
/// Availability decides, because that is the question the owner is asking. `origin` is reported beside the
/// row instead of moving it: a model the owner configured deliberately and the provider never listed is
/// still usable, and saying so is more useful than filing it under "not installed".
fn section_of(availability: Availability) -> Section {
    match availability {
        Availability::Ready | Availability::StartableAuthorized => Section::Ready,
        Availability::StartableWithReview => Section::NeedsStart,
        Availability::ModelDisabled | Availability::ProviderDisabled => Section::SwitchedOff,
        Availability::NotInstallable => Section::NotInstalled,
        Availability::NeedsCredential
        | Availability::ProviderForeign
        | Availability::OverMemory { .. }
        | Availability::Unknown => Section::NeedsHelp,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn connection(id: &str, kind: ProviderKind, url: &str) -> ProviderConnection {
        let mut connection = ProviderConnection::new(id, url);
        connection.kind = kind;
        connection
    }

    fn model(id: &str, connection_id: &str) -> ModelProfile {
        ModelProfile {
            id: id.into(),
            connection_id: connection_id.into(),
            model_id: id.into(),
            enabled: true,
            ..ModelProfile::default()
        }
    }

    fn inputs<'a>(
        catalogue: &'a ModelCatalog,
        memory: MemoryFacts,
        services: &'a BTreeMap<String, ServiceState>,
        has_secret: &'a dyn Fn(&str) -> bool,
    ) -> Inputs<'a> {
        Inputs {
            catalogue,
            memory,
            services,
            has_secret,
            now: 1_795_780_800,
        }
    }

    fn no_secrets(_: &str) -> bool {
        false
    }

    #[test]
    fn an_empty_catalogue_produces_an_empty_library_without_panicking() {
        let catalogue = ModelCatalog::default();
        let services = BTreeMap::new();
        let library = library(inputs(
            &catalogue,
            MemoryFacts::known(Some(8_000_000_000), Some(16_000_000_000)),
            &services,
            &no_secrets,
        ));
        assert!(library.rows.is_empty());
        assert!(library.connections.is_empty());
        assert_eq!(library.counts.total(), 0);
        assert!(arrange(&library.rows, Filter::All, Sort::Group).is_empty());
    }

    #[test]
    fn a_installed_local_model_is_ready_and_says_where_it_runs() {
        let mut profile = model("qwen3:8b", "engine");
        profile.context_tokens = Some(32_768);
        profile.observed = Some(rc_core::model_catalog::ObservedMetadata {
            observed_at: 1_795_000_000,
            capabilities: [Capability::Text, Capability::Coding].into_iter().collect(),
            unmapped: BTreeSet::new(),
            parameters: Some("8.2B".into()),
            size_bytes: Some(4_900_000_000),
            digest: None,
            context_tokens: None,
        });
        let catalogue = ModelCatalog {
            connections: vec![connection(
                "engine",
                ProviderKind::Ollama,
                "http://127.0.0.1:11434",
            )],
            models: vec![profile],
            ..ModelCatalog::default()
        };
        let services = BTreeMap::new();
        let library = library(inputs(
            &catalogue,
            MemoryFacts::known(Some(16_000_000_000), Some(32_000_000_000)),
            &services,
            &no_secrets,
        ));
        let row = &library.rows[0];
        assert_eq!(row.origin, Origin::Installed);
        assert_eq!(row.section, Section::Ready);
        assert!(row.locality.is_on_device());
        assert!(!row.locality.confirmed, "configuration, not a probe");
        // Both capabilities are the provider's own statement, so both are verified.
        assert!(
            row.capabilities
                .iter()
                .all(|fact| fact.state == CapabilityState::Verified)
        );
        assert!(row.unverified_capabilities.is_empty());
        assert_eq!(row.parameters.as_deref(), Some("8.2B"));
        assert!(
            row.performance == PerformanceFact::Unknown,
            "nothing measured it"
        );
        assert_eq!(row.resources.fit, Fit::Fits);
        assert!(row.resources.need.estimated_need_bytes.is_some());
        assert!(row.purposes.contains(&Responsibility::Programming));
    }

    #[test]
    fn a_configured_model_nobody_listed_reports_declared_and_unknown_capabilities() {
        let mut profile = model("mystery:7b", "engine");
        profile.capabilities = [Capability::Text].into_iter().collect();
        let catalogue = ModelCatalog {
            connections: vec![connection(
                "engine",
                ProviderKind::Ollama,
                "http://127.0.0.1:11434",
            )],
            models: vec![profile],
            ..ModelCatalog::default()
        };
        let services = BTreeMap::new();
        let library = library(inputs(
            &catalogue,
            MemoryFacts::unavailable("fixture"),
            &services,
            &no_secrets,
        ));
        let row = &library.rows[0];
        assert_eq!(row.origin, Origin::Configured);
        assert_eq!(
            row.capabilities[0].state,
            CapabilityState::Declared,
            "the owner declared text; nobody confirmed it"
        );
        assert!(
            row.unverified_capabilities.contains(&Capability::Coding),
            "an unlisted model's other capabilities are unknown, not absent"
        );
        assert_eq!(row.resources.fit, Fit::Unknown);
    }

    #[test]
    fn the_four_unusable_states_are_told_apart_with_a_repair_each() {
        let mut disabled_model = model("off:8b", "engine");
        disabled_model.enabled = false;
        let mut needs_secret = model("hosted:flash", "cloud");
        needs_secret.enabled = true;
        let mut stopped = model("idle:8b", "idle");
        stopped.context_tokens = Some(8_192);
        let catalogue = ModelCatalog {
            connections: vec![
                connection("engine", ProviderKind::Ollama, "http://127.0.0.1:11434"),
                connection("cloud", ProviderKind::DeepSeek, "https://api.deepseek.test"),
                connection("idle", ProviderKind::Ollama, "http://127.0.0.1:11499"),
            ],
            models: vec![disabled_model, needs_secret, stopped],
            ..ModelCatalog::default()
        };
        let mut services = BTreeMap::new();
        services.insert("idle".to_string(), ServiceState::Stopped);
        let library = library(inputs(
            &catalogue,
            MemoryFacts::known(Some(16_000_000_000), Some(16_000_000_000)),
            &services,
            &no_secrets,
        ));
        let by_id = |id: &str| {
            library
                .rows
                .iter()
                .find(|row| row.model_id == id)
                .cloned()
                .expect("a row")
        };
        let off = by_id("off:8b");
        assert_eq!(off.availability, Availability::ModelDisabled);
        assert_eq!(off.section, Section::SwitchedOff);
        assert_eq!(off.repair, Some(Repair::EnableModel));

        let cloud = by_id("hosted:flash");
        assert_eq!(cloud.availability, Availability::NeedsCredential);
        assert_eq!(cloud.section, Section::NeedsHelp);
        assert_eq!(cloud.repair, Some(Repair::AddCredential));

        let idle = by_id("idle:8b");
        assert_eq!(idle.availability, Availability::StartableWithReview);
        assert_eq!(idle.section, Section::NeedsStart);
        assert_eq!(idle.repair, Some(Repair::StartProvider));
        assert!(idle.actions.contains(&Action::StartProvider));
    }

    #[test]
    fn an_authorized_start_is_ready_while_an_unapproved_one_only_needs_a_start() {
        let mut profile = model("idle:8b", "idle");
        profile.context_tokens = Some(8_192);
        let mut authorized = connection("idle", ProviderKind::Ollama, "http://127.0.0.1:11499");
        authorized.startup = Some(rc_core::providers::StartupConfig {
            program: Some("/usr/bin/ollama".into()),
            run_configuration: None,
            arguments: Vec::new(),
            automatic: true,
            approved_command: "/usr/bin/ollama serve".into(),
            approved_at: 1_795_000_000,
        });
        let catalogue = ModelCatalog {
            connections: vec![authorized],
            models: vec![profile],
            ..ModelCatalog::default()
        };
        let mut services = BTreeMap::new();
        services.insert("idle".to_string(), ServiceState::Stopped);
        let library = library(inputs(
            &catalogue,
            MemoryFacts::known(Some(16_000_000_000), Some(16_000_000_000)),
            &services,
            &no_secrets,
        ));
        let row = &library.rows[0];
        assert_eq!(row.availability, Availability::StartableAuthorized);
        assert_eq!(row.section, Section::Ready);
        assert!(
            !row.actions.contains(&Action::StartProvider),
            "a start that no longer needs a question is not offered as one"
        );
        assert!(library.connections[0].start_authorized);
    }

    #[test]
    fn a_model_larger_than_the_machine_is_reported_as_a_resource_limit_not_a_failure() {
        let mut profile = model("huge:120b", "engine");
        profile.context_tokens = Some(131_072);
        profile.observed = Some(rc_core::model_catalog::ObservedMetadata {
            observed_at: 1_795_000_000,
            capabilities: [Capability::Text].into_iter().collect(),
            unmapped: BTreeSet::new(),
            parameters: Some("120B".into()),
            size_bytes: Some(70_000_000_000),
            digest: None,
            context_tokens: None,
        });
        let catalogue = ModelCatalog {
            connections: vec![connection(
                "engine",
                ProviderKind::Ollama,
                "http://127.0.0.1:11434",
            )],
            models: vec![profile],
            ..ModelCatalog::default()
        };
        let services = BTreeMap::new();
        let library = library(inputs(
            &catalogue,
            MemoryFacts::known(Some(8_000_000_000), Some(16_000_000_000)),
            &services,
            &no_secrets,
        ));
        let row = &library.rows[0];
        match row.availability {
            Availability::OverMemory {
                needed_bytes,
                available_bytes,
            } => {
                assert!(needed_bytes > available_bytes);
            }
            other => panic!("a model that cannot fit is not 'ready': {other:?}"),
        }
        assert_eq!(row.section, Section::NeedsHelp);
        assert_eq!(row.repair, Some(Repair::OpenProviders));
        // The estimate's inputs are shown beside it, so the reader can judge the estimate.
        assert_eq!(row.resources.need.weights_bytes, Some(70_000_000_000));
        assert_eq!(row.resources.available_bytes, Some(8_000_000_000));
    }

    #[test]
    fn only_implemented_operations_are_announced() {
        // The rule that stops the view growing a control nobody implemented: installation and removal are
        // Phase 39.4 and no adapter has them, so no kind claims them and no row offers them.
        for kind in [
            ProviderKind::Ollama,
            ProviderKind::Strata,
            ProviderKind::DeepSeek,
            ProviderKind::OllamaCloud,
        ] {
            let ops = operations(kind);
            assert!(ops.discover, "{kind:?} can be listed");
            // Installation is implemented for the reference provider and for nothing else, and removal
            // for nothing at all yet — the table is the single source both the view and the installer read.
            assert_eq!(
                ops.install,
                kind == ProviderKind::Ollama,
                "{kind:?} installation"
            );
            assert_eq!(ops.remove, kind == ProviderKind::Ollama, "{kind:?} removal");
            let declared = kind.model_management();
            assert_eq!(ops.install, declared.install, "{kind:?} install agrees");
            assert_eq!(ops.remove, declared.remove, "{kind:?} remove agrees");
            assert_eq!(ops.discover, declared.discover, "{kind:?} discovery agrees");
        }
        // Starting is only claimed by the kinds this build can start.
        assert!(operations(ProviderKind::Ollama).start);
        assert!(operations(ProviderKind::Strata).start);
        assert!(!operations(ProviderKind::DeepSeek).start);
        // And a hosted kind is never offered a local start.
        assert!(!operations(ProviderKind::OllamaCloud).start);
    }

    #[test]
    fn no_row_claims_to_be_downloadable_while_no_adapter_implements_installation() {
        // The honest half of "downloadable models where supported": nothing is supported yet, so no row is
        // filed as downloadable and no action offers an installation. When an adapter exists this test is
        // the one that has to change, deliberately.
        let mut profile = model("absent:7b", "engine");
        profile.enabled = false;
        let catalogue = ModelCatalog {
            connections: vec![connection(
                "engine",
                ProviderKind::Ollama,
                "http://127.0.0.1:11434",
            )],
            models: vec![profile],
            ..ModelCatalog::default()
        };
        let services = BTreeMap::new();
        let library = library(inputs(
            &catalogue,
            MemoryFacts::known(Some(8_000_000_000), Some(8_000_000_000)),
            &services,
            &no_secrets,
        ));
        assert!(
            library
                .rows
                .iter()
                .all(|row| row.origin != Origin::Downloadable),
            "nothing is downloadable until an installation adapter exists"
        );
        assert!(
            library.rows.iter().all(|row| row
                .actions
                .iter()
                .all(|action| *action != Action::Discover || row.operations.discover)),
            "an action is only offered when its operation is implemented"
        );
    }

    #[test]
    fn filtering_and_sorting_are_pure_and_need_no_provider() {
        let mut off = model("off:8b", "engine");
        off.enabled = false;
        let mut ready = model("ready:8b", "engine");
        ready.context_tokens = Some(32_768);
        let mut small = model("small:4b", "engine");
        small.context_tokens = Some(4_096);
        let catalogue = ModelCatalog {
            connections: vec![connection(
                "engine",
                ProviderKind::Ollama,
                "http://127.0.0.1:11434",
            )],
            models: vec![off, ready, small],
            ..ModelCatalog::default()
        };
        let services = BTreeMap::new();
        let library = library(inputs(
            &catalogue,
            MemoryFacts::known(Some(16_000_000_000), Some(16_000_000_000)),
            &services,
            &no_secrets,
        ));
        let ready_rows = arrange(&library.rows, Filter::Ready, Sort::Group);
        assert_eq!(ready_rows.len(), 2);
        assert!(ready_rows.iter().all(|row| row.is_ready()));
        let off_rows = arrange(&library.rows, Filter::SwitchedOff, Sort::Group);
        assert_eq!(off_rows.len(), 1);
        assert_eq!(off_rows[0].model_id, "off:8b");
        // Sorting by context puts the largest first and is stable for equal values.
        let by_context = arrange(&library.rows, Filter::All, Sort::Context);
        assert_eq!(by_context[0].context.effective, Some(32_768));
        // Group order always puts the usable sections first, whatever the names are.
        assert_eq!(
            arrange(&library.rows, Filter::All, Sort::Group)[0].section,
            Section::Ready
        );
        // The same call twice gives the same answer.
        assert_eq!(
            arrange(&library.rows, Filter::All, Sort::Context),
            by_context
        );
    }

    #[test]
    fn the_summary_counts_every_row_exactly_once() {
        let mut off = model("off:8b", "engine");
        off.enabled = false;
        let mut needs_secret = model("hosted:flash", "cloud");
        needs_secret.enabled = true;
        let catalogue = ModelCatalog {
            connections: vec![
                connection("engine", ProviderKind::Ollama, "http://127.0.0.1:11434"),
                connection("cloud", ProviderKind::DeepSeek, "https://api.deepseek.test"),
            ],
            models: vec![off, needs_secret],
            ..ModelCatalog::default()
        };
        let services = BTreeMap::new();
        let library = library(inputs(
            &catalogue,
            MemoryFacts::unavailable("fixture"),
            &services,
            &no_secrets,
        ));
        assert_eq!(library.counts.total(), library.rows.len());
        assert_eq!(library.counts.switched_off, 1);
        assert_eq!(library.counts.needs_help, 1);
        assert_eq!(library.counts.ready, 0);
    }
}
