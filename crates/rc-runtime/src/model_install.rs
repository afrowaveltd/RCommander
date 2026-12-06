//! The reviewed installation of one model through the provider's own interface (Phase 39.4).
//!
//! Installing a model is the one management operation that spends a user's bandwidth and disk, so this
//! module is built around three rules that a surface cannot be trusted to remember:
//!
//! 1. **Nothing starts without a review, and the review comes from facts.** [`review`] gathers what this
//!    build actually knows — the provider and its identifier, the model store when it can be named, the
//!    size the provider reported (if it did), the free space on the volume, and the memory the model will
//!    want — and records every missing fact as an [`Uncertainty`]. Nothing is estimated into existence: an
//!    unknown size stays unknown, and a review with unknowns is still useful because it says which ones.
//! 2. **Progress is measured, not simulated.** [`InstallProgress`] aggregates the frames the provider
//!    sends. A percentage appears only when the announced total is known; speed is bytes over elapsed
//!    time; the remaining time appears only when both exist. A frame this build does not understand is
//!    tolerated, because a renamed status is not a failed download.
//! 3. **A successful response is not a successful installation.** [`verify`] asks the provider's own
//!    listing afterwards and looks for that exact model. Verification failure is reported as one, and it
//!    is a different outcome from a failed transfer.
//!
//! Cancellation is the transport's ([`rc_llm::http::StreamControl`]): the connection closes, and nothing
//! is deleted — not the model already stored, not a layer another model shares, and not a partial
//! download. The provider owns its store; this module never writes to it.

use crate::provider_view;
use rc_core::hardware::{DiskFacts, Fit, MemoryFacts, NeedEstimate};
use rc_core::providers::{ModelManagement, ProviderConnection, ProviderKind};
use rc_llm::http::StreamControl;
use rc_llm::{LlmError, Provider, PullEvent, PullRequest};
use std::time::{Duration, Instant};

/// What the caller already knows about the identifier being installed.
///
/// The catalogue holds what the provider last reported, so a review can be built without asking the
/// engine anything — which is what keeps opening a review free of network traffic. `present` says the
/// provider is already listing it; `size_bytes` is the size the provider reported, when it reported one.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KnownModel {
    pub present: bool,
    pub size_bytes: Option<u64>,
    /// The artifact revision currently recorded for this identifier, when one is recorded.
    ///
    /// This is what turns a download of a known identifier into a *replacement* the owner is told about:
    /// the review can say which revision it would replace, and the verification can say whether the
    /// revision actually changed.
    pub installed_digest: Option<String>,
}

/// What this build can tell an owner before a download starts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstallReview {
    pub connection_id: String,
    /// The provider implementation's own name (`ollama`).
    pub kind: String,
    /// The identifier exactly as the provider will receive it.
    pub model: String,
    /// True when the provider already lists this model, so the download may be a no-op re-verification.
    pub already_present: bool,
    /// The revision this download would replace, when the identifier is installed with a known one.
    ///
    /// `None` means an installation rather than a replacement, which is a different thing to tell an owner:
    /// an update can change the behaviour, capabilities and performance of work they already rely on.
    pub replaces: Option<String>,
    /// Where the engine keeps models, when this build can name it honestly.
    pub destination: Option<String>,
    /// The size the provider reported for this model, when it reported one.
    pub expected_bytes: Option<u64>,
    /// Free space on the volume holding the store, when it could be read.
    pub disk: DiskFacts,
    /// How much of the volume to keep free while downloading.
    pub headroom_bytes: u64,
    /// Whether the expected download fits.
    pub fit: Fit,
    /// What the model is estimated to need once installed.
    pub need: NeedEstimate,
    /// Memory this machine has, when the operating system said.
    pub memory: MemoryFacts,
    /// Every fact this review could not establish.
    pub uncertainty: Vec<Uncertainty>,
}

/// A fact the review could not establish.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Uncertainty {
    /// The provider did not report the download size.
    Size,
    /// The engine did not report its model store, so the destination is the documented default.
    DestinationDefaulted,
    /// The volume's free space could not be read.
    DiskSpace,
    /// This machine's memory could not be read.
    Memory,
    /// Nothing has measured how fast this machine downloads.
    TransferSpeed,
}

impl Uncertainty {
    pub fn code(self) -> &'static str {
        match self {
            Uncertainty::Size => "install.unknown.size",
            Uncertainty::DestinationDefaulted => "install.unknown.destination",
            Uncertainty::DiskSpace => "install.unknown.disk",
            Uncertainty::Memory => "install.unknown.memory",
            Uncertainty::TransferSpeed => "install.unknown.speed",
        }
    }
}

/// Why an installation cannot be offered at all.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InstallRefusal {
    /// This provider kind implements no installation, so no control should exist.
    NotSupported { kind: String },
    /// No identifier was given.
    NoModel,
    /// The identifier cannot be a model name.
    BadIdentifier { model: String },
    /// The endpoint is not on this machine, so its store and disk cannot be inspected.
    RemoteEngine,
    /// The download would not fit in what is free.
    NoRoom {
        needed_bytes: u64,
        available_bytes: u64,
    },
}

impl InstallRefusal {
    /// Stable code an ordinary user can be shown.
    pub fn code(&self) -> &'static str {
        match self {
            InstallRefusal::NotSupported { .. } => "install.refused.unsupported",
            InstallRefusal::NoModel => "install.refused.no_model",
            InstallRefusal::BadIdentifier { .. } => "install.refused.identifier",
            InstallRefusal::RemoteEngine => "install.refused.remote",
            InstallRefusal::NoRoom { .. } => "install.refused.room",
        }
    }
}

/// How much space to keep free on the model store's volume during a download.
///
/// A downloaded model is unpacked beside its compressed layers, so the transient peak is larger than the
/// final size. Two gibibytes is a stated, conservative allowance rather than a measurement, and the
/// review shows it beside the figures so a reader can judge it.
pub const DOWNLOAD_HEADROOM_BYTES: u64 = 2 * 1024 * 1024 * 1024;

/// The model store this build may name for a loopback engine.
///
/// Ollama documents `OLLAMA_MODELS`, defaulting to `~/.ollama/models`. The *client* can read its own
/// environment, but a server someone else started has its own — so this reports the documented default and
/// records that it was defaulted, rather than claiming to know what the engine chose.
pub const OLLAMA_DEFAULT_STORE: &str = ".ollama/models";

/// The home directory this process knows about, when it knows one.
fn home_directory() -> Option<std::path::PathBuf> {
    let variable = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    std::env::var_os(variable)
        .map(std::path::PathBuf::from)
        .filter(|path| !path.as_os_str().is_empty())
}

/// Gather what is known about installing `model` on `connection`.
///
/// `listed` is the provider's current listing when a caller already has one: a model that is present is
/// worth saying out loud before a download that may only re-verify it.
pub fn review(
    connection: &ProviderConnection,
    model: &str,
    known: KnownModel,
    memory: MemoryFacts,
) -> Result<InstallReview, InstallRefusal> {
    let management = connection.kind.model_management();
    if !management.install {
        return Err(InstallRefusal::NotSupported {
            kind: connection.kind.label().to_string(),
        });
    }
    let model = model.trim();
    if model.is_empty() {
        return Err(InstallRefusal::NoModel);
    }
    if !is_plausible_identifier(model) {
        return Err(InstallRefusal::BadIdentifier {
            model: model.to_string(),
        });
    }
    // A remote engine's store, disk and unpacking happen on another machine; this build cannot inspect
    // them, and a review that guessed would be worse than no review.
    if !connection.looks_local() {
        return Err(InstallRefusal::RemoteEngine);
    }
    let already_present = known.present;
    let expected_bytes = known.size_bytes;
    let replaces = known.installed_digest.clone().filter(|_| known.present);

    let mut uncertainty = Vec::new();
    let mut destination = None;
    let disk = match home_directory() {
        Some(home) => {
            destination = Some(
                home.join(OLLAMA_DEFAULT_STORE)
                    .to_string_lossy()
                    .into_owned(),
            );
            uncertainty.push(Uncertainty::DestinationDefaulted);
            DiskFacts::for_path(&home)
        }
        None => {
            uncertainty.push(Uncertainty::DiskSpace);
            DiskFacts::unavailable("this build could not find the home directory")
        }
    };
    if !disk.is_known() {
        uncertainty.push(Uncertainty::DiskSpace);
    }
    if !memory.is_known() {
        uncertainty.push(Uncertainty::Memory);
    }
    // Nothing has measured a download on this machine, so a transfer estimate would be invented.
    uncertainty.push(Uncertainty::TransferSpeed);
    let need = rc_core::hardware::estimated_need_bytes(expected_bytes, None);
    let (fit, refusal) = match expected_bytes {
        Some(bytes) => {
            let fit = rc_core::hardware::fits_on_disk(bytes, &disk, DOWNLOAD_HEADROOM_BYTES);
            let refusal = match fit {
                Fit::Exceeds {
                    needed_bytes,
                    available_bytes,
                } => Some(InstallRefusal::NoRoom {
                    needed_bytes,
                    available_bytes,
                }),
                _ => None,
            };
            (fit, refusal)
        }
        None => {
            uncertainty.push(Uncertainty::Size);
            (Fit::Unknown, None)
        }
    };
    if let Some(refusal) = refusal {
        return Err(refusal);
    }
    uncertainty.sort();
    uncertainty.dedup();
    Ok(InstallReview {
        connection_id: connection.id.clone(),
        kind: connection.kind.label().to_string(),
        model: model.to_string(),
        already_present,
        replaces,
        destination,
        expected_bytes,
        disk,
        headroom_bytes: DOWNLOAD_HEADROOM_BYTES,
        fit,
        need,
        memory,
        uncertainty,
    })
}

/// True when this text could be a provider model identifier.
///
/// Deliberately conservative: an identifier is a registry path with an optional tag, so it may contain
/// letters, digits and `._-/:@`, and nothing else. The engine rejects more than this, but a review that
/// passes an obviously impossible name through to the server has wasted the owner's click.
fn is_plausible_identifier(model: &str) -> bool {
    if model.is_empty()
        || model.chars().count() > 200
        || !model
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-' | '/' | ':' | '@'))
        || model.starts_with('/')
        || model.starts_with(':')
    {
        return false;
    }
    // A registry path is a path in name only: `..` and empty components would let a name mean a place in
    // the engine's store rather than a model in it, so they are refused before the engine sees them.
    model.split('/').all(|component| {
        !component.is_empty()
            && component != "."
            && component != ".."
            && !component.starts_with(':')
    })
}

/// What the download is doing right now, aggregated across the layers the provider mentions.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct InstallProgress {
    /// The provider's own words for the current step, bounded and never a provider body.
    pub operation: String,
    /// Bytes confirmed so far, summed over the layers that reported them.
    pub downloaded_bytes: u64,
    /// Bytes announced so far, summed over the layers that reported them.
    pub total_bytes: Option<u64>,
    /// Measured bytes per second since the download began, when enough time has passed to measure it.
    pub bytes_per_second: Option<u64>,
    /// Time left, only when both a total and a measured speed exist.
    pub remaining: Option<Duration>,
    /// Layers this build has heard about.
    pub layers: usize,
}

impl InstallProgress {
    /// A percentage, only when a total was announced.
    ///
    /// A percentage of an unknown total would be an invention, and it would also be *wrong*: the provider
    /// announces layers as it discovers them, so an early figure moves backwards. A caller that shows this
    /// is showing a real ratio of announced bytes.
    pub fn percent(&self) -> Option<u8> {
        let total = self.total_bytes?;
        if total == 0 {
            return None;
        }
        let ratio = (self.downloaded_bytes as f64 / total as f64).clamp(0.0, 1.0);
        Some((ratio * 100.0).round() as u8)
    }
}

/// Accumulates provider frames into one progress figure.
///
/// Layers are tracked by digest where the provider gives one, so a repeated frame for a layer replaces its
/// figures rather than adding them twice — a double-counted download would look finished before it is.
#[derive(Debug, Default)]
pub struct ProgressTracker {
    layers: std::collections::BTreeMap<String, (Option<u64>, u64)>,
    unnamed: Option<(Option<u64>, u64)>,
    operation: String,
}

impl ProgressTracker {
    /// A tracker with nothing observed yet.
    pub fn new() -> Self {
        Self::default()
    }

    /// Fold one frame in, returning the aggregated state.
    pub fn observe(&mut self, event: &PullEvent, elapsed: Duration) -> InstallProgress {
        match event {
            PullEvent::Status { operation } => self.operation = operation.clone(),
            PullEvent::Progress {
                operation,
                digest,
                total,
                completed,
            } => {
                self.operation = operation.clone();
                let completed = completed.unwrap_or(0);
                match digest {
                    Some(digest) => {
                        self.layers.insert(digest.clone(), (*total, completed));
                    }
                    // Without a digest the frame cannot be attributed; the last such frame is kept so a
                    // count is never added to itself.
                    None => self.unnamed = Some((*total, completed)),
                }
            }
            PullEvent::Failed { .. } => {}
        }
        self.report(elapsed)
    }

    /// The current aggregate, without folding a new frame in.
    pub fn report(&self, elapsed: Duration) -> InstallProgress {
        let mut downloaded: u64 = 0;
        let mut total: Option<u64> = None;
        let mut any_total = false;
        let mut layers = 0usize;
        let fold = |figures: &(Option<u64>, u64),
                    layers: &mut usize,
                    downloaded: &mut u64,
                    total: &mut Option<u64>,
                    any_total: &mut bool| {
            *layers += 1;
            *downloaded = downloaded.saturating_add(figures.1);
            if let Some(layer_total) = figures.0 {
                *any_total = true;
                *total = Some(total.unwrap_or(0).saturating_add(layer_total));
            }
        };
        for figures in self.layers.values() {
            fold(
                figures,
                &mut layers,
                &mut downloaded,
                &mut total,
                &mut any_total,
            );
        }
        if let Some(figures) = &self.unnamed {
            fold(
                figures,
                &mut layers,
                &mut downloaded,
                &mut total,
                &mut any_total,
            );
        }
        let total_bytes = any_total.then_some(total.unwrap_or(0));
        let seconds = elapsed.as_secs_f64();
        let bytes_per_second = (seconds >= 0.25 && downloaded > 0)
            .then(|| (downloaded as f64 / seconds).round() as u64);
        let remaining = match (total_bytes, bytes_per_second) {
            (Some(total), Some(rate)) if rate > 0 && total > downloaded => {
                Some(Duration::from_secs((total - downloaded) / rate))
            }
            _ => None,
        };
        InstallProgress {
            operation: self.operation.clone(),
            downloaded_bytes: downloaded,
            total_bytes,
            bytes_per_second,
            remaining,
            layers,
        }
    }
}

/// What an installation attempt came to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InstallOutcome {
    /// The provider finished, and its own listing confirms the exact model.
    Installed {
        /// The identifier the provider lists, which may carry its default tag.
        listed: String,
        size_bytes: Option<u64>,
        /// The artifact revision the provider reports now, when it reports one.
        digest: Option<String>,
    },
    /// The transfer finished but the listing does not show the model: not a success.
    Unverified { reason: String },
    /// The owner cancelled. Nothing was deleted.
    Cancelled,
    /// The transfer failed, with the provider's own words when it gave any.
    Failed { reason: String },
}

impl InstallOutcome {
    /// True only when the model is confirmed present.
    pub fn is_success(&self) -> bool {
        matches!(self, InstallOutcome::Installed { .. })
    }
}

/// Run one reviewed installation.
///
/// `control` carries cancellation. The provider's own interface does the work; this function aggregates
/// frames and then *verifies* — a `success` frame and a 200 response are not proof that the model is
/// installed, so the listing is asked afterwards and the outcome says which of the two happened.
pub fn install(
    provider: &dyn Provider,
    connection: &ProviderConnection,
    request: &PullRequest,
    control: &StreamControl,
    on_progress: &mut dyn FnMut(&InstallProgress),
) -> InstallOutcome {
    if !connection.kind.model_management().install {
        return InstallOutcome::Failed {
            reason: format!(
                "{} does not implement model installation",
                connection.kind.label()
            ),
        };
    }
    let mut tracker = ProgressTracker::new();
    let started = Instant::now();
    let mut last_report = Instant::now();
    let mut provider_failure: Option<String> = None;
    let report = |tracker: &ProgressTracker,
                  last: &mut Instant,
                  on_progress: &mut dyn FnMut(&InstallProgress)| {
        // A frame arrives many times a second; the surface only needs a few updates a second to stay
        // responsive, and redrawing on every frame would spend more time painting than downloading.
        if last.elapsed() >= Duration::from_millis(200) {
            *last = Instant::now();
            on_progress(&tracker.report(started.elapsed()));
        }
    };
    let outcome = provider.pull_model(request, control, &mut |event| {
        if let PullEvent::Failed { message } = &event {
            provider_failure = Some(message.clone());
        }
        tracker.observe(&event, started.elapsed());
        report(&tracker, &mut last_report, on_progress);
    });
    if control.is_cancelled() {
        return InstallOutcome::Cancelled;
    }
    let result = match outcome {
        Ok(()) => Ok(()),
        Err(error) => Err(error),
    };
    on_progress(&tracker.report(started.elapsed()));
    if let Some(reason) = provider_failure {
        return InstallOutcome::Failed { reason };
    }
    if let Err(error) = result {
        return InstallOutcome::Failed {
            reason: bounded(&error.to_string()),
        };
    }
    // The transfer claims success. Ask the provider what it actually has.
    verify(provider, connection, request)
}

/// Ask the provider's own listing whether this exact model is installed now.
pub fn verify(
    provider: &dyn Provider,
    connection: &ProviderConnection,
    request: &PullRequest,
) -> InstallOutcome {
    match provider.list_models() {
        Ok(models) => match models
            .into_iter()
            .find(|entry| connection.kind.matches_model_id(&entry.id, &request.model))
        {
            Some(entry) => InstallOutcome::Installed {
                listed: entry.id,
                size_bytes: entry.size,
                digest: entry.digest,
            },
            None => InstallOutcome::Unverified {
                reason: "the provider does not list the model it just transferred".to_string(),
            },
        },
        Err(error) => InstallOutcome::Unverified {
            reason: format!(
                "the provider could not be asked afterwards: {}",
                bounded(&error.to_string())
            ),
        },
    }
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

/// True when this kind's model store is the documented default store.
pub fn uses_default_store(kind: ProviderKind) -> bool {
    // Only the reference implementation documents a store this build names.
    kind == ProviderKind::Ollama
}

/// The credential-free capabilities for a connection, so a view can omit what is not implemented.
pub fn management_of(connection: &ProviderConnection) -> ModelManagement {
    connection.kind.model_management()
}

/// True when a connection is one this build could install on at all.
pub fn can_install(connection: &ProviderConnection) -> bool {
    !provider_view::needs_credential(connection.kind)
        && connection.kind.model_management().install
        && connection.looks_local()
}

/// The provider-supplied error type this module reports through.
pub type InstallError = LlmError;

#[cfg(test)]
mod tests;
