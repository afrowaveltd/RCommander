//! The reviewed model installation in the application (Phase 39.4).
//!
//! Three pieces, and nothing else:
//!
//! * **A review** the owner reads before a byte is downloaded: the provider, the exact identifier, where
//!   the engine keeps its models when this build can name it, the size the provider reported, the free
//!   space, what the model will want in memory, and every fact that could not be established.
//! * **One worker**, started only by [`Model::install_approve`], streaming the provider's own pull through
//!   the shared transport with a [`StreamControl`] for cancellation and a shared progress figure the
//!   surface reads while it redraws.
//! * **A verification step** that asks the provider's listing afterwards, writes the result into the
//!   existing catalogue (switched off, exactly as discovery would), and offers — never performs by
//!   itself — the bounded model test the owner may have asked for in the review.
//!
//! What is deliberately absent: no second model registry, no second transport, no deletion on cancel, no
//! automatic activation and no catalogue entry the owner did not ask for. Opening the review performs no
//! network operation at all, because everything in it comes from the catalogue and one disk reading.

use super::{CommandOutcome, Model};
use rc_core::hardware::MemoryFacts;
use rc_llm::PullRequest;
use rc_llm::http::StreamControl;
use rc_runtime::model_install::{
    self, InstallOutcome, InstallProgress, InstallRefusal, InstallReview, KnownModel,
};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

/// The longest one installation may run before the application gives up on it.
///
/// A download can legitimately take hours on a slow line, so this is a safety ceiling rather than a
/// budget: the owner cancels when they want to stop, and this only prevents a worker that has stopped
/// reporting from being waited on forever.
const INSTALL_CEILING: Duration = Duration::from_secs(6 * 60 * 60);

/// What the owner is looking at while deciding whether to install.
#[derive(Clone, Debug, PartialEq)]
pub struct InstallDraft {
    /// The connection the download would use.
    pub connection: String,
    /// The identifier as typed. Empty until the owner types one.
    pub model: String,
    /// The review for the current identifier, when it could be built.
    pub review: Option<InstallReview>,
    /// Why no review could be built, when that is the case.
    pub refusal: Option<InstallRefusal>,
    /// Whether the owner asked for a bounded model test once the installation verifies.
    pub test_after: bool,
    /// A sentence about the last thing that happened in this window.
    pub status: String,
}

impl InstallDraft {
    /// A draft for one connection, with the review already built for the given identifier.
    fn new(
        connection: String,
        review: Option<InstallReview>,
        refusal: Option<InstallRefusal>,
    ) -> Self {
        Self {
            connection,
            model: review
                .as_ref()
                .map(|review| review.model.clone())
                .unwrap_or_default(),
            review,
            refusal,
            test_after: true,
            status: String::new(),
        }
    }

    /// True when the review's identifier could be installed right now.
    pub fn can_install(&self) -> bool {
        self.review.is_some() && self.refusal.is_none() && !self.model.trim().is_empty()
    }
}

/// One installation in flight.
pub struct InstallJob {
    receiver: Mutex<mpsc::Receiver<InstallOutcome>>,
    control: StreamControl,
    progress: Arc<Mutex<InstallProgress>>,
    /// When the download started, so the safety ceiling can be enforced.
    started: std::time::Instant,
    /// The connection and the identifier as approved, so a later edit cannot change what runs.
    pub connection: String,
    pub model: String,
    /// Whether a bounded model test was asked for after verification.
    pub test_after: bool,
}

impl InstallJob {
    /// The progress figure the worker last wrote.
    pub fn progress(&self) -> InstallProgress {
        self.progress
            .lock()
            .map(|progress| progress.clone())
            .unwrap_or_default()
    }

    /// Collect a finished installation, when it has finished.
    fn poll(&self) -> Option<InstallOutcome> {
        let receiver = self
            .receiver
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        match receiver.try_recv() {
            Ok(outcome) => Some(outcome),
            Err(mpsc::TryRecvError::Disconnected) => Some(InstallOutcome::Failed {
                reason: "the installation worker stopped without an answer".to_string(),
            }),
            Err(mpsc::TryRecvError::Empty) => None,
        }
    }

    /// Ask the worker to stop. Nothing is deleted: the connection closes and the provider keeps whatever
    /// it already stored, which is what "cancel" has to mean for a shared model store.
    fn cancel(&self) {
        self.control.cancel();
    }

    /// True when this download has run past the safety ceiling.
    fn overdue(&self) -> bool {
        self.started.elapsed() >= INSTALL_CEILING
    }
}

impl Model {
    /// Open the installation review for the first connection that can install at all.
    ///
    /// The review is built from the catalogue and one disk reading: no request is made, so opening it is
    /// as free as opening the library.
    pub fn open_install_review(&mut self) -> CommandOutcome {
        let Some(connection) = self.installable_connection() else {
            let text = self.t("install.refused.unsupported");
            self.report_error(text.clone());
            return CommandOutcome::Failed(text);
        };
        self.show_install_window = true;
        self.install_draft = Some(InstallDraft::new(connection, None, None));
        let text = self.t("install.opened");
        self.report(text);
        CommandOutcome::Ok
    }

    /// The first configured connection this build could install a model on, if any.
    pub fn installable_connection(&self) -> Option<String> {
        self.settings
            .agent
            .model_catalog
            .connections
            .iter()
            .find(|connection| model_install::can_install(connection))
            .map(|connection| connection.id.clone())
    }

    /// True while the installation window is open.
    pub fn install_window_open(&self) -> bool {
        self.show_install_window
    }

    /// True while a download is running.
    pub fn install_is_running(&self) -> bool {
        self.install_job.is_some()
    }

    /// The progress of the running download, when one is running.
    pub fn install_progress(&self) -> Option<InstallProgress> {
        self.install_job.as_ref().map(InstallJob::progress)
    }

    /// The review currently shown, when the window is open.
    pub fn install_draft(&self) -> Option<&InstallDraft> {
        self.install_draft.as_ref()
    }

    /// Change the identifier under review, rebuilding the review for it.
    ///
    /// Typing is a *review* action: nothing is downloaded, and the facts shown are the ones the catalogue
    /// already holds for this identifier.
    pub fn install_set_model(&mut self, text: &str) {
        let Some(draft) = self.install_draft.as_mut() else {
            return;
        };
        draft.model = text.to_string();
        let connection = draft.connection.clone();
        let model = draft.model.clone();
        let (review, refusal) = self.build_install_review(&connection, &model);
        if let Some(draft) = self.install_draft.as_mut() {
            draft.review = review;
            draft.refusal = refusal;
        }
    }

    /// Choose the connection the download would use.
    pub fn install_set_connection(&mut self, connection: &str) {
        let Some(draft) = self.install_draft.as_mut() else {
            return;
        };
        draft.connection = connection.to_string();
        let model = draft.model.clone();
        let (review, refusal) = self.build_install_review(connection, &model);
        if let Some(draft) = self.install_draft.as_mut() {
            draft.review = review;
            draft.refusal = refusal;
        }
    }

    /// Ask for a bounded model test after the installation verifies.
    pub fn install_set_test_after(&mut self, test_after: bool) {
        if let Some(draft) = self.install_draft.as_mut() {
            draft.test_after = test_after;
        }
    }

    /// Build the review for one connection and identifier from what is already known.
    fn build_install_review(
        &self,
        connection_id: &str,
        model: &str,
    ) -> (Option<InstallReview>, Option<InstallRefusal>) {
        let catalogue = &self.settings.agent.model_catalog;
        let Some(connection) = catalogue
            .connections
            .iter()
            .find(|connection| connection.id == connection_id)
        else {
            return (None, Some(InstallRefusal::NoModel));
        };
        // What the catalogue already knows about this identifier: whether the provider lists it and the
        // size it reported. A model nobody has listed yet simply has no size, which the review says.
        let known_profile = catalogue.models.iter().find(|profile| {
            profile.connection_id == connection_id
                && connection
                    .kind
                    .matches_model_id(&profile.model_id, model.trim())
        });
        let known = KnownModel {
            present: known_profile.is_some_and(|profile| profile.observed.is_some()),
            size_bytes: known_profile
                .and_then(|profile| profile.observed.as_ref())
                .and_then(|observed| observed.size_bytes),
            // The revision currently recorded, so a download of a known identifier is reported as the
            // replacement it is rather than as a fresh installation.
            installed_digest: known_profile
                .and_then(|profile| profile.observed.as_ref())
                .and_then(|observed| observed.digest.clone()),
        };
        match model_install::review(connection, model, known, MemoryFacts::now()) {
            Ok(review) => (Some(review), None),
            Err(refusal) => (None, Some(refusal)),
        }
    }

    /// Start the reviewed download.
    ///
    /// This is the only path to a download: it requires an open review whose identifier produced one, and
    /// it is audited like every other consequential action. The identifier and connection are copied into
    /// the job so editing the text field afterwards cannot change what is running.
    pub fn install_approve(&mut self) -> CommandOutcome {
        if self.install_is_running() {
            let text = self.t("install.busy");
            self.report_error(text.clone());
            return CommandOutcome::Failed(text);
        }
        let Some(draft) = self.install_draft.as_ref() else {
            return CommandOutcome::None;
        };
        let Some(review) = draft.review.clone() else {
            let text = self.t("install.refused.no_model");
            self.report_error(text.clone());
            return CommandOutcome::Failed(text);
        };
        if !draft.can_install() {
            let text = self.t("install.refused.no_model");
            self.report_error(text.clone());
            return CommandOutcome::Failed(text);
        }
        let Some(connection) = self
            .settings
            .agent
            .model_catalog
            .connections
            .iter()
            .find(|connection| connection.id == review.connection_id)
            .cloned()
        else {
            let text = self.t("install.refused.unsupported");
            self.report_error(text.clone());
            return CommandOutcome::Failed(text);
        };
        let provider = match self.provider_for_connection(&connection) {
            Ok(provider) => provider,
            Err(message) => {
                self.report_error(message.clone());
                return CommandOutcome::Failed(message);
            }
        };
        let request = PullRequest {
            model: review.model.clone(),
        };
        // The owner approved this exact line; the audit trail records the decision and, later, what it
        // came to — an approved action that then failed is a different record from one never run.
        if let Ok(mut log) = self.audit.lock() {
            log.record(
                "ui",
                "model.install",
                &format!("{}/{}", connection.base_url, review.model),
                "",
                rc_core::audit::Verdict::Approved,
                &format!(
                    "{} bytes expected; {} available",
                    review
                        .expected_bytes
                        .map(|bytes| bytes.to_string())
                        .unwrap_or_else(|| "unknown".to_string()),
                    review
                        .disk
                        .available_bytes
                        .map(|bytes| bytes.to_string())
                        .unwrap_or_else(|| "unknown".to_string())
                ),
            );
        }
        let (sender, receiver) = mpsc::channel();
        let progress = Arc::new(Mutex::new(InstallProgress::default()));
        let worker_progress = progress.clone();
        let control = StreamControl::default();
        let worker_control = control.clone();
        let worker_connection = connection.clone();
        let test_after = draft.test_after;
        let model_name = review.model.clone();
        // A dedicated worker rather than the wizard task: a download has no sensible deadline, and the
        // owner cancels it. The primitives are the ones the rest of the application uses — a thread, a
        // channel and the shared transport's cancellation.
        std::thread::spawn(move || {
            let outcome = model_install::install(
                provider.as_ref(),
                &worker_connection,
                &request,
                &worker_control,
                &mut |observed| {
                    if let Ok(mut slot) = worker_progress.lock() {
                        *slot = observed.clone();
                    }
                },
            );
            let _ = sender.send(outcome);
        });
        self.install_job = Some(InstallJob {
            receiver: Mutex::new(receiver),
            control,
            progress,
            started: std::time::Instant::now(),
            connection: review.connection_id.clone(),
            model: model_name.clone(),
            test_after,
        });
        let text = self.tf("install.running", &[("model", &model_name)]);
        if let Some(draft) = self.install_draft.as_mut() {
            draft.status = text.clone();
        }
        self.report(text);
        CommandOutcome::Ok
    }

    /// Ask the running download to stop.
    pub fn install_cancel(&mut self) -> CommandOutcome {
        let Some(job) = self.install_job.as_ref() else {
            return CommandOutcome::None;
        };
        job.cancel();
        let text = self.t("install.cancelled");
        if let Some(draft) = self.install_draft.as_mut() {
            draft.status = text.clone();
        }
        self.report(text);
        CommandOutcome::Ok
    }

    /// Collect progress and a finished installation; returns true when the state changed.
    ///
    /// A finished installation is verified before it is reported: the worker's outcome already distinguishes
    /// "the listing confirms it" from "the transfer finished and the listing disagrees", and only the first
    /// is a success.
    pub fn poll_install(&mut self) -> bool {
        let Some(job) = self.install_job.as_ref() else {
            return false;
        };
        // A worker that has stopped reporting must not be waited on forever. This is a ceiling, not a
        // budget: the owner cancels when they want to stop.
        if job.overdue() {
            let model = job.model.clone();
            job.cancel();
            self.install_job = None;
            let text = self.tf("install.failed", &[("reason", &self.t("install.timeout"))]);
            if let Some(draft) = self.install_draft.as_mut() {
                draft.status = text.clone();
            }
            self.audit_install("", &model, rc_core::audit::Verdict::Refused, &text);
            self.report_error(text);
            return true;
        }
        // Publish the latest progress so the window redraws meaningfully while the worker runs.
        let progress = job.progress();
        if let Some(draft) = self.install_draft.as_mut()
            && !draft.status.is_empty()
            && progress.layers > 0
        {
            draft.status = String::new();
        }
        let Some(outcome) = job.poll() else {
            return true;
        };
        let connection = job.connection.clone();
        let model = job.model.clone();
        let test_after = job.test_after;
        self.install_job = None;
        match outcome {
            InstallOutcome::Installed {
                listed,
                size_bytes,
                digest,
            } => {
                let replaces = self
                    .install_draft
                    .as_ref()
                    .and_then(|draft| draft.review.as_ref())
                    .and_then(|review| review.replaces.clone());
                self.install_succeeded(
                    &connection,
                    &listed,
                    size_bytes,
                    digest,
                    replaces,
                    test_after,
                );
            }
            InstallOutcome::Unverified { reason } => {
                let text = self.tf("install.unverified", &[("reason", &reason)]);
                self.audit_install(
                    &connection,
                    &model,
                    rc_core::audit::Verdict::Refused,
                    &reason,
                );
                if let Some(draft) = self.install_draft.as_mut() {
                    draft.status = text.clone();
                }
                self.report_error(text);
            }
            InstallOutcome::Cancelled => {
                let text = self.t("install.cancelled");
                self.audit_install(&connection, &model, rc_core::audit::Verdict::Denied, &text);
                if let Some(draft) = self.install_draft.as_mut() {
                    draft.status = text.clone();
                }
                self.report(text);
            }
            InstallOutcome::Failed { reason } => {
                let text = self.tf("install.failed", &[("reason", &reason)]);
                self.audit_install(
                    &connection,
                    &model,
                    rc_core::audit::Verdict::Refused,
                    &reason,
                );
                if let Some(draft) = self.install_draft.as_mut() {
                    draft.status = text.clone();
                }
                self.report_error(text);
            }
        }
        true
    }

    /// Write a verified installation into the catalogue and report it.
    fn install_succeeded(
        &mut self,
        connection: &str,
        listed: &str,
        size_bytes: Option<u64>,
        digest: Option<String>,
        replaces: Option<String>,
        test_after: bool,
    ) {
        // An artifact change is not a metadata refresh: what was measured about the previous revision does
        // not describe this one, so the recorded runtime observation is retired. Discovery does the same
        // when it sees a new digest, and this makes the case true even if the caller never rediscovers.
        let artifact_changed = replaces
            .as_deref()
            .zip(digest.as_deref())
            .is_some_and(|(before, after)| before != after);
        if artifact_changed
            && let Some(profile) = self
                .settings
                .agent
                .model_catalog
                .models
                .iter_mut()
                .find(|profile| profile.model_id == listed)
        {
            // The provider confirmed its weights, but at a *different* revision: an observation about the
            // previous artifact is not evidence about this one, so it is retired rather than carried over.
            profile.runtime_locality = None;
        }
        // The catalogue is updated by the same discovery the provider page runs: a newly installed model
        // arrives switched off, and an existing entry is refreshed rather than duplicated, because
        // discovery keys on the binding rather than on the identifier the owner typed.
        let mut catalogue = std::mem::take(&mut self.settings.agent.model_catalog);
        let discovery = self.discover_connection_in(&mut catalogue, connection);
        self.settings.agent.model_catalog = catalogue;
        if discovery.is_ok() {
            self.mark_settings_dirty();
        }
        let size = size_bytes.map(install_size).unwrap_or_default();
        let text = self.tf("install.installed", &[("model", listed), ("size", &size)]);
        self.audit_install(connection, listed, rc_core::audit::Verdict::Allowed, &text);
        if let Some(draft) = self.install_draft.as_mut() {
            draft.status = text.clone();
        }
        self.report(text);
        // The model arrives switched off: selecting it is the owner's decision, and a test is the only
        // thing this application does with it, and only because it was asked for.
        if test_after {
            let _ = self.refresh_ai_models();
            let _ = self.test_ai_model_named(listed);
        }
    }

    /// Record what came of an approved installation.
    fn audit_install(
        &self,
        connection: &str,
        model: &str,
        verdict: rc_core::audit::Verdict,
        detail: &str,
    ) {
        let endpoint = self
            .settings
            .agent
            .model_catalog
            .connections
            .iter()
            .find(|candidate| candidate.id == connection)
            .map(|candidate| candidate.base_url.clone())
            .unwrap_or_else(|| connection.to_string());
        if let Ok(mut log) = self.audit.lock() {
            log.record(
                "ui",
                "model.install_outcome",
                &format!("{endpoint}/{model}"),
                "",
                verdict,
                detail,
            );
        }
    }
}

/// A size in the words an owner reads, for the phrases that show one.
pub fn install_size(bytes: u64) -> String {
    if bytes >= 1_073_741_824 {
        format!("{:.1} GB", bytes as f64 / 1_073_741_824.0)
    } else if bytes >= 1_048_576 {
        format!("{:.0} MB", bytes as f64 / 1_048_576.0)
    } else {
        format!("{:.0} kB", bytes as f64 / 1024.0)
    }
}
