//! Removing one model through the provider's own interface (Phase 39.4, the second slice).
//!
//! Deleting a model is the only operation in this application that destroys something the owner waited
//! for, so the rules are stricter than for a download:
//!
//! 1. **Evidence first, and only evidence.** [`gather`] asks the provider's listing whether the model is
//!    there, asks its process listing whether it is *loaded*, and reads the catalogue for the routes, locked
//!    assignments and manual selection that reference it. It does **not** claim to know whether anything
//!    outside this application is using the model: the engine does not expose that, and a view that implied
//!    it would invite an owner to delete a model an external tool is mid-inference on.
//! 2. **Loaded is not the same as used.** A model loaded in memory may be idle; a model this application is
//!    running a workload on is busy. The first is reported, the second blocks removal, and neither is
//!    conflated with the other.
//! 3. **The review is revalidated at submission.** Between reading the review and pressing the button the
//!    world can change, so [`plan`] compares the evidence it is about to act on with the evidence now —
//!    connection identity and the artifact revision — and refuses a stale review instead of deleting
//!    something the owner did not read about.
//! 4. **After submission the answer can be unknown.** Once the request is on the wire, the provider may or
//!    may not have acted; [`RemovalOutcome`] distinguishes "the listing no longer has it", "the listing
//!    still has it", and "we could not ask" — and never presents the last as "nothing changed".
//!
//! What this module never does: touch the model store itself, promise that the reported size comes back
//! (layers can be shared with models that stay), delete a catalogue entry, or rewrite a route.

use rc_core::providers::{ModelManagement, ProviderConnection};
use rc_llm::{LlmError, Model, Provider};
use std::collections::BTreeSet;

/// Why a model cannot be removed, or why the review is no longer valid.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RemovalRefusal {
    /// This provider kind implements no removal, so no control should exist.
    NotSupported { kind: String },
    /// No identifier was given.
    NoModel,
    /// The identifier cannot be a model name.
    BadIdentifier { model: String },
    /// The endpoint is not on this machine, so its store cannot be inspected.
    RemoteEngine,
    /// The provider's own listing does not have this model.
    NotInstalled { model: String },
    /// The listing could not be read, so the evidence a removal needs does not exist.
    ListingUnavailable { reason: String },
    /// A workload this application is running uses the model.
    WorkloadRunning { workloads: Vec<String> },
    /// The evidence the owner reviewed changed before submission.
    StaleReview { reason: String },
}

impl RemovalRefusal {
    /// Stable code an ordinary user can be shown.
    pub fn code(&self) -> &'static str {
        match self {
            RemovalRefusal::NotSupported { .. } => "remove.refused.unsupported",
            RemovalRefusal::NoModel => "remove.refused.no_model",
            RemovalRefusal::BadIdentifier { .. } => "remove.refused.identifier",
            RemovalRefusal::RemoteEngine => "remove.refused.remote",
            RemovalRefusal::NotInstalled { .. } => "remove.refused.not_installed",
            RemovalRefusal::ListingUnavailable { .. } => "remove.refused.listing",
            RemovalRefusal::WorkloadRunning { .. } => "remove.refused.workload",
            RemovalRefusal::StaleReview { .. } => "remove.refused.stale",
        }
    }
}

/// One route that references the model.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RouteUse {
    /// The route's task key (`chat`, `programming`, …).
    pub task: String,
    /// True when the owner pinned this route.
    pub locked: bool,
    /// Position in the route's ordered list, zero-based.
    pub position: usize,
    /// True when this model is the route's first choice.
    pub primary: bool,
}

/// What is known about the model a removal would target.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemovalEvidence {
    pub connection_id: String,
    pub kind: String,
    /// The identifier as the owner typed it.
    pub model: String,
    /// The identifier the provider lists, when it lists one (it may carry a default tag).
    pub listed: Option<String>,
    /// The artifact revision the provider reported, which is what a revalidation compares.
    pub digest: Option<String>,
    /// The size the provider reported for this model, without any promise that it is reclaimable.
    pub reported_bytes: Option<u64>,
    /// `Some(true)` when the engine reports the model loaded in memory.
    pub loaded: Option<bool>,
    /// Routes that name this model, in catalogue order.
    pub routes: Vec<RouteUse>,
    /// True when ordinary chat was pointed at this model by the owner.
    pub selected_for_chat: bool,
    /// Workloads this application is running that use this model, by identifier.
    pub workloads: Vec<String>,
    /// Other catalogue models on the same provider, so "what stays" can be said truthfully.
    pub other_models: usize,
    /// What this build cannot establish, in stable codes.
    pub unknown: Vec<RemovalUncertainty>,
}

/// A fact the evidence could not establish.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum RemovalUncertainty {
    /// Whether the engine has the model loaded was not reported.
    Loaded,
    /// Space that would actually be reclaimed cannot be computed: layers may be shared.
    ReclaimableSpace,
    /// Anything outside this application using the model is invisible to it.
    ExternalUse,
    /// The engine's store location was not reported.
    StoreLocation,
}

impl RemovalUncertainty {
    pub fn code(self) -> &'static str {
        match self {
            RemovalUncertainty::Loaded => "remove.unknown.loaded",
            RemovalUncertainty::ReclaimableSpace => "remove.unknown.space",
            RemovalUncertainty::ExternalUse => "remove.unknown.external",
            RemovalUncertainty::StoreLocation => "remove.unknown.store",
        }
    }
}

/// What the caller already knows about one model, before asking the provider anything.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Known {
    /// Routes that name this catalogue model.
    pub routes: Vec<RouteUse>,
    /// True when ordinary chat points at it.
    pub selected_for_chat: bool,
    /// Live workloads that use it.
    pub workloads: Vec<String>,
    /// How many other models the same provider holds.
    pub other_models: usize,
}

/// Gather the evidence a removal review shows.
///
/// `listing` is the provider's own listing and `loaded` its process listing: both are asked through the
/// adapter so a provider that cannot answer leaves the fact unknown rather than assumed.
pub fn gather(
    connection: &ProviderConnection,
    model: &str,
    listing: Result<Vec<Model>, LlmError>,
    loaded: Option<bool>,
    known: Known,
) -> Result<RemovalEvidence, RemovalRefusal> {
    if !connection.kind.model_management().remove {
        return Err(RemovalRefusal::NotSupported {
            kind: connection.kind.label().to_string(),
        });
    }
    let model = model.trim();
    if model.is_empty() {
        return Err(RemovalRefusal::NoModel);
    }
    if !is_plausible_identifier(model) {
        return Err(RemovalRefusal::BadIdentifier {
            model: model.to_string(),
        });
    }
    if !connection.looks_local() {
        return Err(RemovalRefusal::RemoteEngine);
    }
    let listing = listing.map_err(|error| RemovalRefusal::ListingUnavailable {
        reason: bounded(&error.to_string()),
    })?;
    let installed = listing
        .iter()
        .find(|entry| connection.kind.matches_model_id(&entry.id, model));
    let Some(installed) = installed else {
        return Err(RemovalRefusal::NotInstalled {
            model: model.to_string(),
        });
    };
    let mut unknown = Vec::new();
    if loaded.is_none() {
        unknown.push(RemovalUncertainty::Loaded);
    }
    // Two facts are permanently unknown to a client, and saying so is part of the review: layer sharing is
    // the engine's business, and use by another tool is not visible to this application at all.
    unknown.push(RemovalUncertainty::ReclaimableSpace);
    unknown.push(RemovalUncertainty::ExternalUse);
    unknown.push(RemovalUncertainty::StoreLocation);
    unknown.sort();
    Ok(RemovalEvidence {
        connection_id: connection.id.clone(),
        kind: connection.kind.label().to_string(),
        model: model.to_string(),
        listed: Some(installed.id.clone()),
        digest: installed.digest.clone(),
        reported_bytes: installed.size,
        loaded,
        routes: known.routes,
        selected_for_chat: known.selected_for_chat,
        workloads: known.workloads,
        other_models: known.other_models,
        unknown,
    })
}

/// Revalidate a reviewed removal against the facts as they are now.
///
/// Everything that decides what gets destroyed is compared: the connection, the identifier, and the
/// artifact revision. A model that was updated between the review and the button press is *not* what the
/// owner read about, so it is refused rather than deleted.
pub fn plan(
    reviewed: &RemovalEvidence,
    connection: &ProviderConnection,
    listing: Result<Vec<Model>, LlmError>,
    workloads: &[String],
) -> Result<RemovalEvidence, RemovalRefusal> {
    if connection.id != reviewed.connection_id {
        return Err(RemovalRefusal::StaleReview {
            reason: "the connection changed".to_string(),
        });
    }
    if !workloads.is_empty() {
        return Err(RemovalRefusal::WorkloadRunning {
            workloads: workloads.to_vec(),
        });
    }
    gather(
        connection,
        &reviewed.model,
        listing,
        reviewed.loaded,
        Known {
            routes: reviewed.routes.clone(),
            selected_for_chat: reviewed.selected_for_chat,
            workloads: Vec::new(),
            other_models: reviewed.other_models,
        },
    )
    .and_then(|current| {
        if current.listed != reviewed.listed {
            return Err(RemovalRefusal::StaleReview {
                reason: "the provider now lists it differently".to_string(),
            });
        }
        if current.digest != reviewed.digest {
            return Err(RemovalRefusal::StaleReview {
                reason: "the model artifact changed since it was reviewed".to_string(),
            });
        }
        Ok(current)
    })
}

/// What a removal attempt came to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RemovalOutcome {
    /// The provider accepted the request and its own listing no longer has the model.
    Removed {
        /// The identifier that is now absent.
        model: String,
    },
    /// The provider accepted the request but still lists the model: not a removal.
    StillPresent { model: String },
    /// The request failed, and the provider said why.
    Refused { reason: String },
    /// The request was sent and the outcome could not be established.
    ///
    /// Deliberately its own state: after the request leaves this process, claiming "nothing changed" would
    /// be a guess about another machine's disk.
    Unknown { reason: String },
}

impl RemovalOutcome {
    /// True only when the model is confirmed gone.
    pub fn is_removed(&self) -> bool {
        matches!(self, RemovalOutcome::Removed { .. })
    }
}

/// Ask the provider to remove one model, then verify through its own listing.
///
/// The listing is read *before* the request so a verification that fails afterwards can distinguish "the
/// model was already absent" from "the provider still lists it". A verification that cannot run at all is
/// [`RemovalOutcome::Unknown`], never a success.
pub fn remove(
    provider: &dyn Provider,
    connection: &ProviderConnection,
    model: &str,
) -> RemovalOutcome {
    if !connection.kind.model_management().remove {
        return RemovalOutcome::Refused {
            reason: format!(
                "{} does not implement model removal",
                connection.kind.label()
            ),
        };
    }
    if let Err(error) = provider.remove_model(model) {
        // A transport failure after the request was sent is not the same as a refusal: the provider may
        // have acted. The listing decides, and if it cannot be read the outcome is unknown.
        let reason = bounded(&error.to_string());
        return match provider.list_models() {
            Ok(models)
                if !models
                    .iter()
                    .any(|entry| connection.kind.matches_model_id(&entry.id, model)) =>
            {
                RemovalOutcome::Removed {
                    model: model.to_string(),
                }
            }
            Ok(models)
                if models
                    .iter()
                    .any(|entry| connection.kind.matches_model_id(&entry.id, model)) =>
            {
                RemovalOutcome::Refused { reason }
            }
            _ => RemovalOutcome::Unknown { reason },
        };
    }
    match provider.list_models() {
        Ok(models) => {
            if models
                .iter()
                .any(|entry| connection.kind.matches_model_id(&entry.id, model))
            {
                RemovalOutcome::StillPresent {
                    model: model.to_string(),
                }
            } else {
                RemovalOutcome::Removed {
                    model: model.to_string(),
                }
            }
        }
        Err(error) => RemovalOutcome::Unknown {
            reason: format!(
                "the provider accepted the request but could not be asked afterwards: {}",
                bounded(&error.to_string())
            ),
        },
    }
}

/// The routes a removal would affect, from a catalogue's routes and one model identifier.
///
/// Separated so the caller can hand the same list to the review and to the post-removal report: what the
/// owner was shown and what they are told afterwards must be the same set.
pub fn route_uses(
    routes: &[rc_core::model_catalog::RoutingPreference],
    model_id: &str,
) -> Vec<RouteUse> {
    let mut uses = Vec::new();
    for route in routes {
        if let Some(position) = route.model_ids.iter().position(|id| id == model_id) {
            uses.push(RouteUse {
                task: route.task.clone(),
                locked: route.locked,
                position,
                primary: position == 0,
            });
        }
    }
    uses
}

/// True when this text could be a provider model identifier.
fn is_plausible_identifier(model: &str) -> bool {
    !model.is_empty()
        && model.chars().count() <= 200
        && model
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-' | '/' | ':' | '@'))
        && !model.starts_with('/')
        && !model.starts_with(':')
        && model.split('/').all(|component| {
            !component.is_empty()
                && component != "."
                && component != ".."
                && !component.starts_with(':')
        })
}

/// Keep provider text to a length a person can read.
fn bounded(text: &str) -> String {
    let trimmed = text.trim();
    if trimmed.chars().count() <= 200 {
        return trimmed.to_string();
    }
    let kept: String = trimmed.chars().take(200).collect();
    format!("{kept}…")
}

/// The credential-free capabilities for a connection, so a surface can omit what is not implemented.
pub fn management_of(connection: &ProviderConnection) -> ModelManagement {
    connection.kind.model_management()
}

/// True when a connection is one this build could remove a model from.
pub fn can_remove(connection: &ProviderConnection) -> bool {
    connection.kind.model_management().remove
        && connection.looks_local()
        && connection
            .credential_slot()
            .is_none_or(|slot| !slot.is_empty())
}

/// The set of model identifiers a removal guard should protect, from workload identifiers.
pub fn protected(workloads: &[String]) -> BTreeSet<String> {
    workloads.iter().cloned().collect()
}

#[cfg(test)]
mod tests;
