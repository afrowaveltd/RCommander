//! Draft and safely create one new document from the conversation's sources (#58).
//!
//! Three decisions are kept apart here, because conflating them is how a new document
//! ends up destroying an old one: what the owner asked for (the objective), where it goes
//! (a destination the owner names), and what happens if something is already there (a
//! collision answer). The model only ever supplies the body; the application supplies the
//! provenance section, resolves the name and performs the create.

use super::Model;
use crate::model::CommandOutcome;
use rc_core::artifacts::{self, CollisionChoice};
use rc_core::error::CoreError;
use rc_core::policy::{Decision, Operation, Request};
use rc_core::staged_output::Directory;
use rc_llm::ChatRequest;
use rc_runtime::document_draft::{DocumentDraft, DraftSource, SynthesisRequest, suggested_name};
use rc_runtime::workspace_synthesis::WorkspaceSynthesis;
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[cfg(test)]
mod workspace_tests;

/// Where one document draft stands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DocumentStage {
    /// Waiting for the model to compose the body.
    Composing,
    /// Composition ended without a reviewable answer.
    Failed,
    /// The body is ready and shows the exact target before anything is written.
    Review,
    /// The destination exists and the owner must choose what happens.
    Collision,
    /// A document was created, at this exact path.
    Created(PathBuf),
}

/// A new document being composed, reviewed and created.
#[derive(Clone, Debug)]
pub struct DocumentState {
    pub objective: String,
    directory: Arc<Directory>,
    /// The name as the owner will see it. Editable until the file is created.
    pub name: String,
    /// The composed body, without the application's provenance section.
    pub body: String,
    provenance: String,
    pub stage: DocumentStage,
    /// The identity of the file that was already at the destination when it was reviewed.
    ///
    /// An overwrite replaces only these bytes: it is captured when the target is shown and
    /// compared again immediately before the replacement.
    collision: Option<artifacts::OriginalSnapshot>,
    /// Where the copy of that file will be kept, as shown in the review.
    backup: Option<PathBuf>,
    /// What the measurement behind this draft did and did not read, already localized.
    pub survey: Option<String>,
    /// True when the analysis behind the draft was partial.
    pub partial: bool,
    /// The problem that stopped creation, already localized.
    pub problem: Option<String>,
}

impl DocumentState {
    /// The destination this draft would create.
    pub fn destination(&self) -> PathBuf {
        self.directory.path().join(&self.name)
    }
}

/// Everything the store fallback needs that is not the model.
struct StoreFallback<'a> {
    document: &'a DocumentState,
    name: &'a str,
    contents: &'a str,
    expected: &'a artifacts::OriginalSnapshot,
    store: &'a rc_core::backups::BackupStore,
    now: i64,
    out: &'a mut Option<(artifacts::Replacement, bool)>,
}

/// One composing job on a worker thread.
pub struct DocumentJob {
    receiver: std::sync::mpsc::Receiver<Result<String, String>>,
    control: rc_llm::StreamControl,
    pub partial: bool,
}

enum Composition {
    Single(SynthesisRequest),
    Workspace {
        synthesis: WorkspaceSynthesis,
        instructions: String,
        context: u64,
    },
}

impl Drop for DocumentJob {
    fn drop(&mut self) {
        self.control.cancel();
    }
}

/// Why a draft could not start.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DraftRefusal {
    /// No analysed sources to synthesize.
    NoSources,
    /// Nothing has been reported yet.
    NoReports,
    /// The evidence behind this document could not be revalidated against its source.
    Evidence(String),
    /// The destination cannot be written, with a localized reason.
    Destination(String),
    /// The folder cannot host guarded placement, with the platform's own reason.
    Folder(rc_core::staged_output::PlacementProblem),
    /// The owner's request for the document is empty.
    NoObjective,
    /// The request cannot fit the window.
    Context,
    /// A composing job is already running.
    Busy,
    /// The conversation is private and the provider is not verified local.
    NotLocal(String),
    /// No provider is configured.
    NoProvider(String),
}

impl Model {
    /// True while a document is being composed, so the surface keeps redrawing.
    pub fn chat_document_is_composing(&self) -> bool {
        self.chat_session.document_job.is_some()
    }

    /// The document draft, if one is open.
    pub fn chat_document(&self) -> Option<&DocumentState> {
        self.chat_session.document.as_ref()
    }

    /// The folder a new document is created in unless the owner changes it.
    ///
    /// It follows the same deterministic rule as the source selection: the first visible
    /// local panel that is not showing the chat, left before right. That is the directory
    /// the owner is looking at when the analysis is open, so the destination is explicit
    /// and visible without a second picker. A panel showing something that is not a local
    /// directory contributes nothing, so the destination is never guessed.
    pub fn chat_document_default_directory(&self) -> Option<PathBuf> {
        for side in [crate::Side::Left, crate::Side::Right] {
            if self.panel_shows_chat(side) {
                continue;
            }
            if let rc_core::location::Location::Local(path) = self.panel(side).location() {
                return Some(path.clone());
            }
        }
        None
    }

    /// Default name suggested for a new document, so the field starts useful.
    pub fn chat_document_suggested_name(&self) -> String {
        let objective = if self.chat_session.input.trim().is_empty() {
            self.chat_session
                .document
                .as_ref()
                .map(|document| document.objective.as_str())
                .unwrap_or_default()
        } else {
            self.chat_session.input.trim()
        };
        suggested_name(objective, "md")
    }

    /// Record the state of whatever is already at the reviewed destination.
    ///
    /// The overwrite path compares against this, so "the destination exists" is answered
    /// about the bytes the owner was shown rather than about whatever is there later.
    fn remember_collision(&mut self) {
        let Some(document) = &mut self.chat_session.document else {
            return;
        };
        let destination = document.destination();
        if artifacts::is_occupied(&destination) {
            document.collision = artifacts::OriginalSnapshot::capture(&destination).ok();
            // The copy is named here, at review time, so the owner sees the exact file
            // that will preserve what they are about to replace.
            document.backup = Some(artifacts::backup_beside(&destination));
        } else {
            document.collision = None;
            document.backup = None;
        }
    }

    /// The provenance section this draft would append, for tests and the review surface.
    pub fn chat_document_provenance(&self) -> Option<&str> {
        self.chat_session
            .document
            .as_ref()
            .map(|draft| draft.provenance.as_str())
    }

    /// Where the review says the previous file will be kept, when it exists.
    pub fn chat_document_backup_path(&self) -> Option<&std::path::Path> {
        self.chat_session
            .document
            .as_ref()?
            .backup
            .as_deref()
            .filter(|_| {
                self.chat_session
                    .document
                    .as_ref()
                    .is_some_and(|draft| artifacts::is_occupied(&draft.destination()))
            })
    }

    /// Replace the destination name before anything is created.
    pub fn chat_document_set_name(&mut self, name: &str) -> CommandOutcome {
        let Some(directory) = self
            .chat_document()
            .map(|document| document.directory.clone())
        else {
            return CommandOutcome::None;
        };
        match artifacts::destination_for(directory.path(), name) {
            Ok(path) => {
                if let Some(document) = &mut self.chat_session.document {
                    document.name = path
                        .file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                        .unwrap_or_else(|| name.to_string());
                    document.problem = None;
                    // A new name is a new collision question.
                    if !matches!(
                        document.stage,
                        DocumentStage::Composing | DocumentStage::Failed
                    ) {
                        document.stage = DocumentStage::Review;
                    }
                }
                self.remember_collision();
                CommandOutcome::Ok
            }
            Err(error) => {
                let message = self.tf(
                    "artifact.destination.invalid",
                    &[("reason", &error.to_string())],
                );
                self.report_error(&message);
                CommandOutcome::Failed(message)
            }
        }
    }

    /// Compose a new document from the analysed sources.
    ///
    /// The destination is preflighted *before* any inference, so a known impossibility is
    /// reported in milliseconds instead of after an expensive model call. Nothing is
    /// created here: the body is composed, then reviewed, then created on an explicit
    /// answer.
    pub fn chat_document_begin(
        &mut self,
        directory: &Path,
        name: &str,
        objective: &str,
    ) -> CommandOutcome {
        match self.begin_document(directory, name, objective) {
            Ok(()) => CommandOutcome::Ok,
            Err(refusal) => {
                let message = self.draft_refusal_message(&refusal);
                self.report_error(&message);
                CommandOutcome::Failed(message)
            }
        }
    }

    fn begin_document(
        &mut self,
        directory: &Path,
        name: &str,
        requested: &str,
    ) -> Result<(), DraftRefusal> {
        if self.chat_session.document_job.is_some() {
            return Err(DraftRefusal::Busy);
        }
        // The objective is the owner's own words for this document. It is passed in rather
        // than read from the composer, because the composer text belongs to the question
        // that started the analysis and has already been consumed.
        let objective = requested.trim().to_string();
        if objective.is_empty() {
            return Err(DraftRefusal::NoObjective);
        }
        let destination = artifacts::destination_for(directory, name)
            .map_err(|error| DraftRefusal::Destination(error.to_string()))?;
        // A stable snapshot of the reports, taken before any worker starts.
        let (draft, fully_verified) = self.document_draft(&objective, &destination)?;
        let preference = self.settings.agent.artifact_collision;
        artifacts::preflight(&destination, preference)
            .map_err(|error| DraftRefusal::Destination(error.to_string()))?;
        if let Decision::Deny(denial) = self.decide(&document_create_request(&destination)) {
            return Err(DraftRefusal::Destination(denial.message));
        }
        let guarded = Directory::open_diagnosed(directory).map_err(DraftRefusal::Folder)?;
        let context = self.document_context_budget();
        if let Some(checkpoint) = &self.chat_session.workspace_checkpoint {
            let synthesis = WorkspaceSynthesis::new(draft, checkpoint.document_ranges())
                .map_err(|error| DraftRefusal::Evidence(error.to_string()))?;
            let note = (!fully_verified).then(|| self.t("workspace.read_verified_partial"));
            return self.start_composition(
                guarded,
                name,
                destination,
                objective,
                note,
                Composition::Workspace {
                    synthesis,
                    instructions: self.chat_session.system.clone(),
                    context,
                },
            );
        }
        let mut synthesis = rc_runtime::document_draft::synthesis_request(
            &draft,
            &self.chat_session.system,
            context,
        )
        .map_err(|error| match error {
            rc_runtime::document_draft::DraftError::NoSources => DraftRefusal::NoSources,
            rc_runtime::document_draft::DraftError::NoObjective => DraftRefusal::NoObjective,
            rc_runtime::document_draft::DraftError::ContextTooSmall => DraftRefusal::Context,
        })?;
        if !fully_verified {
            synthesis.partial = true;
            synthesis.provenance.push_str("\n\n");
            synthesis
                .provenance
                .push_str(&self.t("workspace.read_verified_partial"));
        }
        self.start_composition(
            guarded,
            name,
            destination,
            objective,
            None,
            Composition::Single(synthesis),
        )
    }

    /// Compose a document that describes a directory the owner explicitly selected.
    ///
    /// The measurement happens here, before any provider is contacted, and the planned
    /// output name is excluded from its own input so a generated document is never fed
    /// back into the request that would regenerate it.
    pub fn chat_document_begin_directory(
        &mut self,
        request: super::directory::DirectoryRequest,
    ) -> CommandOutcome {
        match self.begin_directory_document(request) {
            Ok(()) => CommandOutcome::Ok,
            Err(refusal) => {
                let message = self.draft_refusal_message(&refusal);
                self.report_error(&message);
                CommandOutcome::Failed(message)
            }
        }
    }

    fn begin_directory_document(
        &mut self,
        request: super::directory::DirectoryRequest,
    ) -> Result<(), DraftRefusal> {
        if self.chat_session.document_job.is_some() {
            return Err(DraftRefusal::Busy);
        }
        let objective = request.objective.trim().to_string();
        if objective.is_empty() {
            return Err(DraftRefusal::NoObjective);
        }
        // A name the owner did not choose is derived from the directory, not invented by
        // the model.
        let name = if request.name.trim().is_empty() {
            format!(
                "{}.md",
                super::directory::directory_label(&request.directory)
            )
        } else {
            request.name.clone()
        };
        let destination = artifacts::destination_for(&request.directory, &name)
            .map_err(|error| DraftRefusal::Destination(error.to_string()))?;
        let preference = self.settings.agent.artifact_collision;
        artifacts::preflight(&destination, preference)
            .map_err(|error| DraftRefusal::Destination(error.to_string()))?;
        let guarded =
            Directory::open_diagnosed(&request.directory).map_err(DraftRefusal::Folder)?;
        if let Decision::Deny(denial) = self.decide(&document_create_request(&destination)) {
            return Err(DraftRefusal::Destination(denial.message));
        }
        // Measure first: no provider is contacted for a directory that cannot be measured,
        // and no byte of a file is read before the owner asked for this specific output.
        let request = request.excluding_output(&name);
        let survey =
            super::directory::survey(&request, &self.policy, chrono::Utc::now().timestamp())
                .map_err(DraftRefusal::Destination)?;
        let draft = rc_runtime::document_draft::DirectoryDraft {
            objective: objective.clone(),
            directory: request.directory.display().to_string(),
            inventory: survey.inventory.report(),
            files: survey.files.clone(),
            not_inspected: survey.not_inspected,
            exclusions: survey.exclusions(),
            complete: survey.complete(),
            suggested_name: name.clone(),
        };
        let context = self.document_context_budget();
        let synthesis = rc_runtime::document_draft::directory_synthesis_request(
            &draft,
            &self.chat_session.system,
            context,
        )
        .map_err(|error| match error {
            rc_runtime::document_draft::DraftError::NoSources => DraftRefusal::NoSources,
            rc_runtime::document_draft::DraftError::NoObjective => DraftRefusal::NoObjective,
            rc_runtime::document_draft::DraftError::ContextTooSmall => DraftRefusal::Context,
        })?;
        let summary = survey
            .outcome_summary()
            .into_iter()
            .map(|(key, count)| self.tf(key, &[("count", &count.to_string())]))
            .collect::<Vec<_>>()
            .join(" · ");
        let note = format!(
            "{} · {}",
            self.tf(
                "ai.document.survey",
                &[
                    ("read", &survey.files.len().to_string()),
                    ("unread", &survey.not_inspected.to_string()),
                ]
            ),
            summary
        );
        self.start_composition(
            guarded,
            &name,
            destination,
            objective,
            Some(note),
            Composition::Single(synthesis),
        )
    }

    /// Contact the composing provider and record the draft state.
    fn start_composition(
        &mut self,
        guarded: Directory,
        name: &str,
        destination: PathBuf,
        objective: String,
        survey: Option<String>,
        composition: Composition,
    ) -> Result<(), DraftRefusal> {
        // Private evidence stays local: the composing provider must have local weights.
        let provider = self
            .ai_provider()
            .ok_or_else(|| DraftRefusal::NoProvider(self.t("ai.provider.unknown")))?;
        if self.chat_is_private()
            && !(rc_core::providers::provider_endpoint_is_local(
                provider.kind(),
                provider.base_url(),
            ) && provider
                .model_details(&self.settings.agent.model)
                .is_ok_and(|details| details.is_some_and(|details| details.local_weights)))
        {
            return Err(DraftRefusal::NotLocal(self.t("ai.privacy.local_only")));
        }
        let (partial, provenance) = match &composition {
            Composition::Single(request) => (request.partial, request.provenance.clone()),
            Composition::Workspace { synthesis, .. } => {
                let mut provenance = synthesis.provenance();
                if let Some(note) = &survey {
                    provenance.push_str(&format!("\n{note}\n"));
                }
                (synthesis.partial() || survey.is_some(), provenance)
            }
        };
        let model = self.settings.agent.model.clone();
        let control = rc_llm::StreamControl::default();
        let (sender, receiver) = std::sync::mpsc::channel();
        let worker_control = control.clone();
        std::thread::spawn(move || {
            if worker_control.is_cancelled() {
                return;
            }
            let ask =
                |request| provider.chat_stream_controlled(&request, &worker_control, &mut |_| {});
            let result = match composition {
                Composition::Single(request) => {
                    match ask(ChatRequest::new(model, request.messages)) {
                        Ok(reply) if !reply.content.trim().is_empty() => Ok(reply.content),
                        Ok(_) => Err("document.compose.empty".to_string()),
                        Err(error) => Err(error.to_string()),
                    }
                }
                Composition::Workspace {
                    synthesis,
                    instructions,
                    context,
                } => {
                    let context = provider
                        .model_context_tokens(&model)
                        .ok()
                        .flatten()
                        .filter(|&value| value > 0)
                        .map_or(context, |actual| actual.min(context));
                    // The provider's own generation ceiling still applies: a document composer
                    // asks the same model every stage, and over-asking `max_tokens` is a request
                    // some servers refuse outright.
                    let provider_cap = provider
                        .generation_capabilities(&model)
                        .ok()
                        .and_then(|capabilities| capabilities.max_generated)
                        .map(|value| value.get());
                    let budget = rc_runtime::analysis_budget::AnalysisBudget::new(
                        rc_runtime::analysis_budget::AnalysisBudgetRequest {
                            context: Some(context),
                            provider_output_cap: provider_cap,
                            ..Default::default()
                        },
                    );
                    synthesis.compose(&instructions, &budget, |request| {
                        use rc_runtime::workspace_synthesis::SynthesisFailure;
                        if worker_control.is_cancelled() {
                            return Err(SynthesisFailure::other(rc_llm::LlmError::new(
                                "Workspace composition was cancelled.",
                            )));
                        }
                        let reply = ask(
                            ChatRequest::new(&model, request.messages)
                                .max_output_tokens(request.output_tokens),
                        )
                        .map_err(SynthesisFailure::other)?;
                        // A stage that ran out of room may finish with more of it; anything else
                        // would fail the same way, so only the first is retryable. The text the
                        // stage wrote is handed over with the reason: the composer continues that
                        // answer rather than paying to write those words a second time.
                        let limited = matches!(
                            reply.done_reason.as_deref(),
                            Some("length" | "max_tokens" | "max_output_tokens")
                        );
                        if limited {
                            return Err(SynthesisFailure::output_limited_with(
                                rc_llm::LlmError::new(
                                    "The model stopped before completing the workspace synthesis stage.",
                                ),
                                reply.content,
                            ));
                        }
                        if reply.wants_tools() {
                            return Err(SynthesisFailure::other(rc_llm::LlmError::new(
                                "The model stopped before completing the workspace synthesis stage.",
                            )));
                        }
                        Ok(reply.content)
                    })
                    .map(|answer| answer.text)
                    .map_err(|error| error.to_string())
                }
            };
            let _ = sender.send(result);
        });
        self.chat_session.document = Some(DocumentState {
            objective,
            directory: Arc::new(guarded),
            name: destination
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| name.to_string()),
            body: String::new(),
            provenance,
            stage: DocumentStage::Composing,
            collision: None,
            backup: None,
            survey,
            partial,
            problem: None,
        });
        self.chat_session.document_job = Some(DocumentJob {
            receiver,
            control,
            partial,
        });
        Ok(())
    }

    /// The draft description the synthesis and provenance use, built from the approved
    /// sources and the reports already committed for each of them.
    fn document_draft(
        &self,
        objective: &str,
        destination: &Path,
    ) -> Result<(DocumentDraft, bool), DraftRefusal> {
        let progress = self
            .chat_session
            .progressive
            .as_ref()
            .ok_or(DraftRefusal::NoSources)?;
        if progress.sources.is_empty() {
            return Err(DraftRefusal::NoSources);
        }
        let fully_verified = self
            .verify_evidence(progress)
            .map_err(DraftRefusal::Evidence)?;
        let mut sources = Vec::new();
        for source in &progress.sources {
            sources.push(DraftSource {
                index: source.index,
                name: source.name.clone(),
                path: source.path.display().to_string(),
                reports: source
                    .findings
                    .iter()
                    .map(|finding| finding.report.clone())
                    .collect(),
                unit: source.unit(),
                covered: source.covered_units(),
                total: source.total_units(),
                encoding: source.target.detected_encoding().map(str::to_string),
            });
        }
        if sources
            .iter()
            .all(|source| source.reports.iter().all(|report| report.trim().is_empty()))
        {
            return Err(DraftRefusal::NoReports);
        }
        let draft = DocumentDraft {
            objective: objective.to_string(),
            sources,
            suggested_name: destination
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default(),
        };
        Ok((draft, fully_verified))
    }

    /// The window a composed document may use.
    ///
    /// A reviewed remote analysis carries no generation diagnostics, but its measured budget is
    /// still in the session and is the window the reports were actually read in. Prefer that
    /// measured fact; only fall back to the resolved diagnostics and the conservative stand-in when
    /// no analysis has reported a window (for example an older session or a directory composition
    /// with no analysed original).
    pub(super) fn document_context_budget(&self) -> u64 {
        self.chat_session
            .analysis_context
            .as_ref()
            .map(|context| context.budget.context)
            .or_else(|| {
                self.chat_session
                    .generation_diagnostics
                    .as_ref()
                    .and_then(|diagnostics| diagnostics.resolved.working_context)
                    .map(std::num::NonZeroU64::get)
            })
            .unwrap_or(rc_runtime::original_analysis::FALLBACK_CONTEXT)
    }

    pub(super) fn draft_refusal_message(&self, refusal: &DraftRefusal) -> String {
        match refusal {
            DraftRefusal::NoSources => self.t("ai.document.no_sources"),
            DraftRefusal::NoReports => self.t("ai.document.no_reports"),
            DraftRefusal::Evidence(message) => message.clone(),
            DraftRefusal::Destination(reason) => {
                self.tf("artifact.destination.unusable", &[("reason", reason)])
            }
            DraftRefusal::Folder(problem) => match problem.detail() {
                Some(reason) => self.tf(problem.key(), &[("reason", reason)]),
                None => self.t(problem.key()),
            },
            DraftRefusal::NoObjective => self.t("ai.document.no_objective"),
            DraftRefusal::Context => self.t("workspace.read_context"),
            DraftRefusal::Busy => self.t("ai.document.busy"),
            DraftRefusal::NotLocal(message) => message.clone(),
            DraftRefusal::NoProvider(message) => message.clone(),
        }
    }

    /// Collect a finished composing job. Returns true when the state changed.
    pub fn poll_document(&mut self) -> bool {
        let Some(job) = self.chat_session.document_job.as_ref() else {
            return false;
        };
        let outcome = match job.receiver.try_recv() {
            Ok(outcome) => outcome,
            Err(std::sync::mpsc::TryRecvError::Empty) => return false,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                Err("The composing provider stopped before returning a document.".into())
            }
        };
        let partial = job.partial;
        self.chat_session.document_job = None;
        match outcome {
            Ok(body) => {
                if let Some(document) = &mut self.chat_session.document {
                    document.body = body;
                    document.partial = partial;
                    document.stage = DocumentStage::Review;
                }
                // The review is the moment the target is shown, so this is where the
                // bytes an overwrite would replace are recorded.
                self.remember_collision();
                true
            }
            Err(error) => {
                let message = if error == "document.compose.empty" {
                    self.t("ai.document.empty")
                } else {
                    self.tf("ai.document.failed", &[("reason", &error)])
                };
                if let Some(document) = &mut self.chat_session.document {
                    document.problem = Some(message.clone());
                    document.stage = DocumentStage::Failed;
                }
                self.report_error(&message);
                true
            }
        }
    }

    /// Cancel composition and close the document preview.
    pub fn chat_document_cancel(&mut self) {
        if let Some(job) = self.chat_session.document_job.take() {
            job.control.cancel();
        }
        self.chat_session.document = None;
    }

    /// Create the reviewed document.
    ///
    /// `choice` answers a collision; when the destination is free it is ignored. The
    /// create is an atomic no-replace open, so nothing can be overwritten except by the
    /// separate overwrite path, which this first slice does not offer.
    pub fn chat_document_create(&mut self, choice: CollisionChoice) -> CommandOutcome {
        let Some(document) = self.chat_session.document.clone() else {
            return CommandOutcome::None;
        };
        if document.stage != DocumentStage::Review && document.stage != DocumentStage::Collision {
            return CommandOutcome::None;
        }
        if document.body.trim().is_empty() {
            return CommandOutcome::None;
        }
        let contents = format!("{}\n{}", document.body.trim_end(), document.provenance);
        let destination = document.destination();
        // Re-check the destination immediately before creating: the answer was given for
        // the target as it was then.
        let effective = match choice {
            // Answering the collision is the approval for the replacement itself; the
            // write is still authorized per path below, and the previous bytes are kept.
            CollisionChoice::Overwrite => CollisionChoice::Overwrite,
            CollisionChoice::Skip => {
                if artifacts::is_occupied(&destination) {
                    let message = self.t("ai.document.skipped");
                    if let Some(document) = &mut self.chat_session.document {
                        document.problem = Some(message);
                    }
                    return CommandOutcome::Ok;
                }
                CollisionChoice::Skip
            }
            CollisionChoice::Name(name) => {
                match artifacts::destination_for(document.directory.path(), &name) {
                    Ok(path) => {
                        let chosen = path
                            .file_name()
                            .map(|file| file.to_string_lossy().into_owned())
                            .unwrap_or_else(|| name.clone());
                        if let Some(document) = &mut self.chat_session.document {
                            document.name = chosen;
                        }
                        self.remember_collision();
                        CollisionChoice::Name(name)
                    }
                    Err(error) => {
                        let message = self.tf(
                            "artifact.destination.invalid",
                            &[("reason", &error.to_string())],
                        );
                        self.report_error(&message);
                        return CommandOutcome::Failed(message);
                    }
                }
            }
            CollisionChoice::AutoRename => CollisionChoice::AutoRename,
        };
        let target = match effective {
            CollisionChoice::Name(_) => self
                .chat_session
                .document
                .as_ref()
                .map(DocumentState::destination),
            _ => Some(destination.clone()),
        };
        let Some(target) = target else {
            return CommandOutcome::None;
        };
        let target_name = target
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default();
        if effective == CollisionChoice::Overwrite {
            return self.overwrite_document(&document, target_name, &contents, &destination);
        }
        match artifacts::create_in(
            &document.directory,
            target_name,
            contents.as_bytes(),
            &effective,
            |candidate| self.authorize_document_create(candidate, &destination),
        ) {
            Ok(created) => {
                let message = self.tf(
                    "ai.document.created",
                    &[("path", &created.display().to_string())],
                );
                if let Some(document) = &mut self.chat_session.document {
                    document.stage = DocumentStage::Created(created.clone());
                    document.name = created
                        .file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    document.problem = None;
                }
                self.chat_session
                    .push(super::Speaker::System, message.clone());
                self.report(message);
                CommandOutcome::Ok
            }
            Err(error) => {
                // A collision that appeared after the review asks the question again.
                let message = self.tf(
                    "ai.document.create_failed",
                    &[("reason", &error.to_string())],
                );
                if let Some(document) = &mut self.chat_session.document {
                    document.stage = if artifacts::is_occupied(&document.destination()) {
                        DocumentStage::Collision
                    } else {
                        DocumentStage::Review
                    };
                    document.problem = Some(message.clone());
                }
                self.report_error(&message);
                CommandOutcome::Failed(message)
            }
        }
    }

    /// Replace the reviewed destination, keeping a verified copy of what was there.
    ///
    /// The snapshot the review recorded is the only thing this will destroy, the write is
    /// authorized for the exact path, and `replace_with_backup` proves the copy before it
    /// publishes. Any refusal leaves the original where it is.
    fn overwrite_document(
        &mut self,
        document: &DocumentState,
        name: &str,
        contents: &str,
        reviewed: &Path,
    ) -> CommandOutcome {
        let Some(expected) = document.collision.clone() else {
            let message = self.t("ai.document.overwrite_unavailable");
            if let Some(document) = &mut self.chat_session.document {
                document.problem = Some(message.clone());
                document.stage = DocumentStage::Collision;
            }
            self.report_error(&message);
            return CommandOutcome::Failed(message);
        };
        // The copy the review named is the preferred place; the profile store is the
        // fallback when the reviewed folder refuses a new entry.
        let planned = document
            .backup
            .as_deref()
            .and_then(|path| path.file_name())
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| artifacts::free_backup_name(reviewed));
        let store = rc_core::backups::BackupStore::in_profile(&self.config_dir());
        let now = chrono::Utc::now().timestamp();
        let authorised_target = reviewed.to_path_buf();
        let authorised_backup = document.directory.path().join(&planned);
        let mut replacement: Option<(artifacts::Replacement, bool)> = None;
        let mut refusal: Option<CoreError> = None;
        {
            let mut authorize = |candidate: &Path| {
                self.authorize_document_write(candidate, &authorised_target, &authorised_backup)
            };
            match artifacts::replace_with_backup(
                &document.directory,
                name,
                contents.as_bytes(),
                &expected,
                &artifacts::BackupTarget::Beside(planned.clone()),
                &mut authorize,
            ) {
                Ok(done) => replacement = Some((done, true)),
                Err(error) => {
                    // Only a copy-related failure falls back: a changed or vanished
                    // original must never be retried somewhere else.
                    if !artifacts::is_backup_failure(&error) {
                        refusal = Some(error);
                    } else if let Err(fallback) = self.overwrite_via_store(StoreFallback {
                        document,
                        name,
                        contents,
                        expected: &expected,
                        store: &store,
                        now,
                        out: &mut replacement,
                    }) {
                        refusal = Some(fallback);
                    }
                }
            }
        }
        let replaced = match (replacement, refusal) {
            (Some((done, _)), _) => Ok(done),
            (None, Some(error)) => Err(error),
            (None, None) => Err(CoreError::Invalid("artifact.replace.failed".into())),
        };
        match replaced {
            Ok(replacement) => {
                // A copy kept beside its original is indexed here so it is as findable as
                // one the store already recorded. A failed record never invalidates the
                // replacement: the copy is on disk either way, and the message still names
                // it.
                let beside = document.backup.as_deref() == Some(replacement.backup.as_path());
                if beside && let Ok(bytes) = std::fs::read(&replacement.backup) {
                    let _ = store.record(rc_core::backups::CopyRecord {
                        original: &replacement.path,
                        copy: &replacement.backup,
                        bytes: &bytes,
                        snapshot: &expected,
                        operation: "replaced by a reviewed new document",
                        now,
                    });
                }
                let message = self.tf(
                    "ai.document.replaced",
                    &[
                        ("path", &replacement.path.display().to_string()),
                        ("backup", &replacement.backup.display().to_string()),
                    ],
                );
                if let Some(document) = &mut self.chat_session.document {
                    document.stage = DocumentStage::Created(replacement.path.clone());
                    document.name = replacement
                        .path
                        .file_name()
                        .map(|file| file.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    document.problem = None;
                    document.collision = None;
                    document.backup = Some(replacement.backup.clone());
                }
                self.chat_session
                    .push(super::Speaker::System, message.clone());
                self.report(message);
                CommandOutcome::Ok
            }
            Err(error) => {
                let reason = self.replace_problem(&error);
                let message = self.tf("ai.document.create_failed", &[("reason", &reason)]);
                if let Some(document) = &mut self.chat_session.document {
                    let destination = document.destination();
                    document.stage = if artifacts::is_occupied(&destination) {
                        DocumentStage::Collision
                    } else {
                        DocumentStage::Review
                    };
                    document.problem = Some(message.clone());
                }
                self.report_error(&message);
                CommandOutcome::Failed(message)
            }
        }
    }

    /// Authorize one path this replacement touches.
    ///
    /// Replacing the reviewed document and creating a copy of it are two different
    /// operations. Each is asked about separately, and only the two exact paths the review
    /// showed inherit its approval; anything else goes through the ordinary policy.
    fn authorize_document_write(
        &mut self,
        candidate: &Path,
        reviewed_target: &Path,
        reviewed_backup: &Path,
    ) -> Result<(), CoreError> {
        let operation = if candidate == reviewed_target {
            Operation::Write
        } else {
            Operation::Create
        };
        let request = Request {
            operation,
            resource: Some(candidate.to_path_buf()),
            destination: None,
            origin: "chat document".into(),
        };
        if let Decision::NeedsApproval { .. } = self.decide(&request) {
            let reviewed = candidate == reviewed_target || candidate == reviewed_backup;
            if !reviewed {
                return Err(CoreError::Invalid(self.t("ai.document.review")));
            }
            self.audit().record(
                &request.origin,
                crate::model::policy::operation_name(operation),
                &candidate.display().to_string(),
                "",
                rc_core::audit::Verdict::Approved,
                "approved by the overwrite answer in document review",
            );
            return Ok(());
        }
        self.evaluate(&request).map_err(CoreError::Invalid)
    }

    /// Retry a replacement whose copy could not stay beside the original.
    ///
    /// The copy moves into the profile's backup store, which the owner authorized for
    /// exactly this purpose; everything else about the replacement is unchanged.
    fn overwrite_via_store(&mut self, request: StoreFallback<'_>) -> Result<(), CoreError> {
        let StoreFallback {
            document,
            name,
            contents,
            expected,
            store,
            now,
            out,
        } = request;
        let reviewed_target = document.destination();
        let mut authorize_store = |candidate: &Path| {
            let request = Request {
                operation: Operation::Create,
                resource: Some(candidate.to_path_buf()),
                destination: None,
                origin: "chat document backup".into(),
            };
            self.evaluate(&request).map_err(CoreError::Invalid)
        };
        let reservation = store.reserve(now, &reviewed_target, &mut authorize_store)?;
        let target = artifacts::BackupTarget::Store {
            directory: reservation.directory.clone(),
            name: reservation.name.clone(),
        };
        let mut authorize = |candidate: &Path| {
            self.authorize_document_write(candidate, &reviewed_target, &reservation.copy())
        };
        let done = artifacts::replace_with_backup(
            &document.directory,
            name,
            contents.as_bytes(),
            expected,
            &target,
            &mut authorize,
        )?;
        // The record must describe the bytes the store now holds, so it is built from the
        // copy the replacement wrote rather than from what the caller believed was there.
        let previous =
            std::fs::read(&done.backup).map_err(|error| CoreError::io(&done.backup, error))?;
        store.finish(
            &reservation,
            rc_core::backups::CopyRecord {
                original: &reviewed_target,
                copy: &done.backup,
                bytes: &previous,
                snapshot: expected,
                operation: "replaced by a reviewed new document",
                now,
            },
        )?;
        *out = Some((done, false));
        Ok(())
    }

    /// True when a verified copy of a replaced document is available to put back.
    pub fn chat_document_can_restore(&self) -> bool {
        let Some(DocumentStage::Created(path)) = self
            .chat_session
            .document
            .as_ref()
            .map(|document| document.stage.clone())
        else {
            return false;
        };
        rc_core::backups::BackupStore::in_profile(&self.config_dir())
            .latest_for(&path)
            .is_some_and(|kept| kept.verify())
    }

    /// Put the preserved version back, through the same reviewed replacement workflow.
    ///
    /// Restoring is itself a destructive change, so it is not a special case: the current
    /// file is fingerprinted, a copy of *it* is taken, and the preserved bytes replace it
    /// atomically. A restore can therefore be undone in the same way as any replacement.
    pub fn chat_document_restore(&mut self) -> CommandOutcome {
        let Some(DocumentStage::Created(path)) = self
            .chat_session
            .document
            .as_ref()
            .map(|document| document.stage.clone())
        else {
            return CommandOutcome::None;
        };
        let store = rc_core::backups::BackupStore::in_profile(&self.config_dir());
        let Some(kept) = store.latest_for(&path) else {
            let message = self.t("ai.document.restore_missing");
            self.report_error(&message);
            return CommandOutcome::Failed(message);
        };
        let bytes = match kept.contents() {
            Ok(bytes) if kept.verify() => bytes,
            _ => {
                let message = self.t("ai.document.restore_missing");
                self.report_error(&message);
                return CommandOutcome::Failed(message);
            }
        };
        let Some(parent) = path.parent() else {
            let message = self.t("ai.document.restore_missing");
            self.report_error(&message);
            return CommandOutcome::Failed(message);
        };
        let name = path
            .file_name()
            .map(|file| file.to_string_lossy().into_owned())
            .unwrap_or_default();
        let directory = match rc_core::staged_output::Directory::open_diagnosed(parent) {
            Ok(directory) => directory,
            Err(problem) => {
                let message = match problem.detail() {
                    Some(reason) => self.tf(problem.key(), &[("reason", reason)]),
                    None => self.t(problem.key()),
                };
                self.report_error(&message);
                return CommandOutcome::Failed(message);
            }
        };
        let current = match artifacts::OriginalSnapshot::capture(&path) {
            Ok(current) => current,
            Err(error) => {
                let message = self.replace_problem(&error);
                self.report_error(&message);
                return CommandOutcome::Failed(message);
            }
        };
        let copy_name = artifacts::free_backup_name(&path);
        let copy_path = parent.join(&copy_name);
        let target = path.clone();
        let mut authorize =
            |candidate: &Path| self.authorize_document_write(candidate, &target, &copy_path);
        let restored = artifacts::replace_with_backup(
            &directory,
            &name,
            &bytes,
            &current,
            &artifacts::BackupTarget::Beside(copy_name),
            &mut authorize,
        );
        match restored {
            Ok(done) => {
                // Index the version this restore displaced, so the older copy is not the
                // only recorded state.
                if let Ok(displaced) = std::fs::read(&done.backup) {
                    let _ = store.record(rc_core::backups::CopyRecord {
                        original: &done.path,
                        copy: &done.backup,
                        bytes: &displaced,
                        snapshot: &current,
                        operation: "restored the preserved version of a document",
                        now: chrono::Utc::now().timestamp(),
                    });
                }
                let message = self.tf(
                    "ai.document.restored",
                    &[
                        ("path", &done.path.display().to_string()),
                        ("backup", &done.backup.display().to_string()),
                    ],
                );
                if let Some(document) = &mut self.chat_session.document {
                    document.problem = None;
                    document.backup = Some(done.backup.clone());
                }
                self.chat_session
                    .push(super::Speaker::System, message.clone());
                self.report(message);
                CommandOutcome::Ok
            }
            Err(error) => {
                let reason = self.replace_problem(&error);
                let message = self.tf("ai.document.restore_failed", &[("reason", &reason)]);
                self.report_error(&message);
                CommandOutcome::Failed(message)
            }
        }
    }

    /// The owner's language for a refused replacement.
    fn replace_problem(&self, error: &CoreError) -> String {
        let text = error.to_string();
        for (key, message) in [
            ("artifact.replace.changed", "ai.document.replace_changed"),
            (
                "artifact.replace.backup_mismatch",
                "ai.document.backup_failed",
            ),
            (
                "artifact.replace.not_a_file",
                "ai.document.replace_not_a_file",
            ),
        ] {
            if text.contains(key) {
                return self.t(message);
            }
        }
        text
    }

    fn authorize_document_create(
        &mut self,
        candidate: &Path,
        reviewed: &Path,
    ) -> Result<(), CoreError> {
        let request = document_create_request(candidate);
        if let Decision::NeedsApproval { .. } = self.decide(&request) {
            // Clicking Create approves the exact path shown in review. A numbered
            // candidate requiring approval must be shown before anything is written.
            if candidate != reviewed {
                if let Some(document) = &mut self.chat_session.document {
                    document.name = candidate
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .into_owned();
                }
                return Err(CoreError::Invalid(self.t("ai.document.review")));
            }
            self.audit().record(
                &request.origin,
                "create",
                &candidate.display().to_string(),
                "",
                rc_core::audit::Verdict::Approved,
                "approved once in document review",
            );
            return Ok(());
        }
        self.evaluate(&request).map_err(CoreError::Invalid)
    }
}

fn document_create_request(path: &Path) -> Request {
    Request {
        operation: Operation::Create,
        resource: Some(path.to_path_buf()),
        destination: None,
        origin: "chat document".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::{CollisionChoice, DocumentStage, artifacts};
    use crate::model::{CommandOutcome, Model, Panel, Side};
    use rc_core::location::Location;
    use rc_llm::ChatRequest;
    use std::sync::{Arc, Mutex};

    fn output_directory(path: &std::path::Path) {
        let builder = std::fs::DirBuilder::new();
        #[cfg(unix)]
        let builder = {
            use std::os::unix::fs::DirBuilderExt;
            let mut builder = builder;
            builder.mode(0o700);
            builder
        };
        builder.create(path).unwrap();
    }

    #[derive(Debug)]
    struct RemoteProbe;

    impl rc_llm::Provider for RemoteProbe {
        fn kind(&self) -> &'static str {
            "ollama"
        }
        fn base_url(&self) -> &str {
            "https://example.invalid"
        }
        fn list_models(&self) -> Result<Vec<rc_llm::Model>, rc_llm::LlmError> {
            panic!("a private document must not list remote models");
        }
        fn model_details(&self, _: &str) -> Result<Option<rc_llm::ModelDetails>, rc_llm::LlmError> {
            panic!("a private document must not probe remote model metadata");
        }
        fn chat(&self, _: &ChatRequest) -> Result<rc_llm::ChatReply, rc_llm::LlmError> {
            panic!("a private document must not contact a remote provider");
        }
    }

    fn model_with_sources(
        files: &[(&str, &str)],
    ) -> (
        tempfile::TempDir,
        tempfile::TempDir,
        Model,
        Arc<Mutex<Vec<ChatRequest>>>,
    ) {
        let (profile, mut model, seen) = super::super::tests::local_tool_model(vec!["reviewed"]);
        let builder = tempfile::Builder::new();
        #[cfg(unix)]
        let builder = {
            use std::os::unix::fs::PermissionsExt;
            let mut builder = builder;
            builder.permissions(std::fs::Permissions::from_mode(0o700));
            builder
        };
        let dir = builder.tempdir().unwrap();
        for (name, body) in files {
            std::fs::write(dir.path().join(name), body).unwrap();
        }
        model.left = Panel::new(Location::local(dir.path()), &model.settings);
        for (name, _) in files {
            model.left.selection.toggle(name);
        }
        model.focus = Side::Left;
        model.settings.agent.profile = "user".into();
        model.settings.agent.sandbox_roots = vec![dir.path().to_string_lossy().into_owned()];
        model.refresh_policy();
        assert_eq!(model.analyze_original(), CommandOutcome::Ok);
        (profile, dir, model, seen)
    }

    #[test]
    fn a_new_document_is_composed_from_the_sources_and_never_replaces_anything() {
        let (_profile, dir, mut model, _seen) = model_with_sources(&[
            ("alpha.log", "ALPHA-PAYLOAD\n"),
            ("beta.log", "BETA-PAYLOAD\n"),
        ]);
        model.chat().input = "Write one report from these two files".into();
        assert_eq!(model.chat_send_from(Some(Side::Right)), CommandOutcome::Ok);
        super::super::tests::settle(&mut model);

        let out = dir.path().join("out");
        output_directory(&out);
        let existing = out.join("report.md");
        std::fs::write(&existing, b"the owner's file").unwrap();

        assert_eq!(
            model.chat_document_begin(&out, "report.md", "Write one report"),
            CommandOutcome::Ok
        );
        // The body arrives from the model, then the document is reviewed, not created.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while model.poll_document().eq(&false) && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let document = model.chat_document().expect("a draft").clone();
        assert_eq!(document.stage, DocumentStage::Review);
        assert!(!document.body.trim().is_empty());
        assert!(!artifacts::is_occupied(&out.join("report_1.md")));

        // Automatically renaming creates beside the existing file and leaves it intact.
        assert_eq!(
            model.chat_document_create(CollisionChoice::AutoRename),
            CommandOutcome::Ok
        );
        assert_eq!(std::fs::read(&existing).unwrap(), b"the owner's file");
        assert!(out.join("report_1.md").is_file());
        let created = std::fs::read_to_string(out.join("report_1.md")).unwrap();
        assert!(created.contains("## Sources"), "{created}");
        assert!(created.contains("alpha.log") && created.contains("beta.log"));
        // The originals are untouched.
        assert_eq!(
            std::fs::read_to_string(dir.path().join("alpha.log")).unwrap(),
            "ALPHA-PAYLOAD\n"
        );
    }

    #[test]
    fn the_saved_document_keeps_the_coverage_from_its_composition_request() {
        let body = "ALPHA-ROW\n".repeat(9000);
        let (_profile, dir, mut model, _seen) = model_with_sources(&[("alpha.log", &body)]);
        model.chat().input = "Review the large log".into();
        assert_eq!(model.chat_send_from(Some(Side::Right)), CommandOutcome::Ok);
        super::super::tests::settle(&mut model);
        let before = model.chat_analysis_sources()[0].covered;
        assert!(before > 0 && before < body.len() as u64);
        assert_eq!(
            model.chat_document_begin(dir.path(), "report.md", "Write a report"),
            CommandOutcome::Ok
        );
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !model.poll_document() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(model.chat_document().unwrap().stage, DocumentStage::Review);

        assert_eq!(model.chat_continue_original(), CommandOutcome::Ok);
        super::super::tests::settle(&mut model);
        let after = model.chat_analysis_sources()[0].covered;
        assert!(after > before);
        assert_eq!(
            model.chat_document_create(CollisionChoice::Skip),
            CommandOutcome::Ok
        );
        let document = std::fs::read_to_string(dir.path().join("report.md")).unwrap();
        assert!(
            document.contains(&format!("{before} of {} bytes analysed", body.len())),
            "{document}"
        );
        assert!(
            !document.contains(&format!("{after} of {} bytes analysed", body.len())),
            "{document}"
        );
    }

    #[test]
    fn a_new_document_cannot_appear_in_a_destination_denied_after_review() {
        let (_profile, dir, mut model, _seen) = model_with_sources(&[("alpha.log", "ALPHA\n")]);
        model.chat().input = "Review the log".into();
        assert_eq!(model.chat_send_from(Some(Side::Right)), CommandOutcome::Ok);
        super::super::tests::settle(&mut model);
        assert_eq!(
            model.chat_document_begin(dir.path(), "report.md", "Write a report"),
            CommandOutcome::Ok
        );
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !model.poll_document() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(model.chat_document().unwrap().stage, DocumentStage::Review);

        let target = dir.path().join("report.md");
        model.policy.deny_paths.push(target.clone());
        assert!(matches!(
            model.chat_document_create(CollisionChoice::Skip),
            CommandOutcome::Failed(_)
        ));
        assert!(!target.exists());
        assert_eq!(model.chat_document().unwrap().body, "reviewed");
    }

    #[test]
    fn composing_a_private_document_refuses_a_remote_provider_before_any_probe() {
        let (_profile, dir, mut model, _seen) = model_with_sources(&[("alpha.log", "ALPHA\n")]);
        model.chat().input = "Review the log".into();
        assert_eq!(model.chat_send_from(Some(Side::Right)), CommandOutcome::Ok);
        super::super::tests::settle(&mut model);
        model.set_ai_provider(Some(Arc::new(RemoteProbe)));
        assert!(matches!(
            model.chat_document_begin(dir.path(), "report.md", "Write a report"),
            CommandOutcome::Failed(_)
        ));
        assert!(model.chat_document().is_none());
        assert!(!dir.path().join("report.md").exists());
    }

    #[test]
    fn stopping_chat_revokes_an_in_progress_document_composition() {
        let (_profile, dir, mut model, _seen) = model_with_sources(&[("alpha.log", "ALPHA\n")]);
        model.chat().input = "Review the log".into();
        assert_eq!(model.chat_send_from(Some(Side::Right)), CommandOutcome::Ok);
        super::super::tests::settle(&mut model);
        assert_eq!(
            model.chat_document_begin(dir.path(), "report.md", "Write a report"),
            CommandOutcome::Ok
        );
        assert!(model.chat_document_is_composing());
        assert_eq!(model.chat_stop(), CommandOutcome::Ok);
        assert!(!model.chat_document_is_composing());
        assert!(!model.poll_document());
        assert!(model.chat_document().is_none());
        assert!(!dir.path().join("report.md").exists());
        assert!(model.chat_analysis_coverage().unwrap().complete);
    }

    #[test]
    fn a_known_destination_problem_stops_before_any_inference() {
        let (_profile, dir, mut model, seen) = model_with_sources(&[("alpha.log", "ALPHA\n")]);
        model.chat().input = "Write a report".into();
        assert_eq!(model.chat_send_from(Some(Side::Right)), CommandOutcome::Ok);
        super::super::tests::settle(&mut model);
        let before = seen.lock().unwrap().len();
        let missing = dir.path().join("absent");
        assert!(matches!(
            model.chat_document_begin(&missing, "report.md", "Write one report"),
            CommandOutcome::Failed(_)
        ));
        assert_eq!(
            seen.lock().unwrap().len(),
            before,
            "a known destination problem must not spend inference"
        );
        assert!(model.chat_document().is_none());
    }

    /// Compose a reviewed draft in `out`, with `existing` already occupying the target.
    fn reviewed_draft_over(model: &mut Model, out: &std::path::Path, existing: &std::path::Path) {
        std::fs::write(existing, b"keep me").unwrap();
        assert_eq!(
            model.chat_document_begin(out, "report.md", "Write one report"),
            CommandOutcome::Ok
        );
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !model.poll_document() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(
            matches!(
                model.chat_document().map(|draft| draft.stage.clone()),
                Some(DocumentStage::Review)
            ),
            "the draft must reach review"
        );
    }

    fn analysis_then_draft() -> (
        tempfile::TempDir,
        tempfile::TempDir,
        Model,
        std::path::PathBuf,
    ) {
        let (profile, dir, mut model, _seen) = model_with_sources(&[("alpha.log", "ALPHA\n")]);
        model.chat().input = "Write a report".into();
        assert_eq!(model.chat_send_from(Some(Side::Right)), CommandOutcome::Ok);
        super::super::tests::settle(&mut model);
        let out = dir.path().join("out");
        output_directory(&out);
        (profile, dir, model, out)
    }

    #[test]
    fn the_review_names_the_copy_that_preserves_the_destination() {
        let (_profile, _dir, mut model, out) = analysis_then_draft();
        let existing = out.join("report.md");
        reviewed_draft_over(&mut model, &out, &existing);
        let shown = model
            .chat_document_backup_path()
            .map(std::path::Path::to_path_buf);
        assert_eq!(shown, Some(out.join("report.md.backup")));
        // An earlier copy is never a candidate for the reviewed one.
        std::fs::write(out.join("report.md.backup"), b"earlier evidence").unwrap();
        let renamed = out.join("report.md");
        assert_eq!(
            model.chat_document_set_name("report.md"),
            CommandOutcome::Ok
        );
        assert_eq!(
            model
                .chat_document_backup_path()
                .map(std::path::Path::to_path_buf),
            Some(out.join("report.md_1.backup"))
        );
        assert_eq!(
            std::fs::read(out.join("report.md.backup")).unwrap(),
            b"earlier evidence"
        );
        assert_eq!(std::fs::read(&renamed).unwrap(), b"keep me");
    }

    #[test]
    fn a_reviewed_overwrite_is_indexed_for_recovery() {
        let (_profile, _dir, mut model, out) = analysis_then_draft();
        let existing = out.join("report.md");
        reviewed_draft_over(&mut model, &out, &existing);
        assert_eq!(
            model.chat_document_create(CollisionChoice::Overwrite),
            CommandOutcome::Ok
        );
        let store = rc_core::backups::BackupStore::in_profile(&model.config_dir());
        let kept = store
            .latest_for(&existing)
            .expect("the replacement is indexed");
        assert_eq!(
            kept.record.original_hash.as_deref(),
            Some(kept.record.backup_hash.as_deref().unwrap())
        );
        assert_eq!(kept.record.original_size, Some(7));
        assert_eq!(
            kept.record.operation.as_deref(),
            Some("replaced by a reviewed new document")
        );
        assert!(kept.record.original_identity.is_some());
        assert!(kept.record.original_modified.is_some());
        assert!(kept.verify());
        assert_eq!(kept.contents().unwrap(), b"keep me");
    }

    #[test]
    fn a_preserved_version_can_be_put_back_and_the_restore_is_reversible() {
        let (_profile, _dir, mut model, out) = analysis_then_draft();
        let existing = out.join("report.md");
        reviewed_draft_over(&mut model, &out, &existing);
        assert!(
            !model.chat_document_can_restore(),
            "nothing is preserved yet"
        );
        assert_eq!(
            model.chat_document_create(CollisionChoice::Overwrite),
            CommandOutcome::Ok
        );
        let created = std::fs::read(&existing).unwrap();
        assert!(model.chat_document_can_restore());
        assert_eq!(model.chat_document_restore(), CommandOutcome::Ok);
        // The reviewed original is back, byte for byte.
        assert_eq!(std::fs::read(&existing).unwrap(), b"keep me");
        // And the version the restore displaced was preserved, so it can be undone. It
        // goes to a *new* copy name: the earlier copy is never overwritten.
        let displaced = model
            .chat_document_backup_path()
            .map(std::path::Path::to_path_buf)
            .expect("the restore names the copy it made");
        assert_eq!(displaced, out.join("report.md_1.backup"));
        assert_eq!(std::fs::read(&displaced).unwrap(), created);
        assert_eq!(
            std::fs::read(out.join("report.md.backup")).unwrap(),
            b"keep me"
        );
    }

    #[test]
    fn a_restore_without_a_verified_copy_is_refused() {
        let (_profile, _dir, mut model, out) = analysis_then_draft();
        let existing = out.join("report.md");
        reviewed_draft_over(&mut model, &out, &existing);
        assert_eq!(
            model.chat_document_create(CollisionChoice::Overwrite),
            CommandOutcome::Ok
        );
        // The recorded copy is destroyed: it is no longer evidence and must not be used.
        let store = rc_core::backups::BackupStore::in_profile(&model.config_dir());
        let kept = store.latest_for(&existing).unwrap();
        std::fs::write(kept.record.backup.clone().unwrap(), b"tampered").unwrap();
        assert!(!model.chat_document_can_restore());
        let before = std::fs::read(&existing).unwrap();
        assert!(matches!(
            model.chat_document_restore(),
            CommandOutcome::Failed(_)
        ));
        assert_eq!(std::fs::read(&existing).unwrap(), before);
    }

    #[test]
    fn a_folder_document_is_measured_read_and_reviewed_before_creation() {
        let (_profile, dir, mut model, _seen) = model_with_sources(&[("alpha.log", "ALPHA\n")]);
        model.chat().input = "Write a report".into();
        assert_eq!(model.chat_send_from(Some(Side::Right)), CommandOutcome::Ok);
        super::super::tests::settle(&mut model);
        // A second, separate folder to document.
        let measured = dir.path().join("project");
        output_directory(&measured);
        output_directory(&measured.join("src"));
        std::fs::write(measured.join("README.md"), "# Project\nA tool.\n").unwrap();
        std::fs::write(measured.join("src/main.rs"), "fn main() {}\n").unwrap();
        std::fs::write(measured.join("Context.md"), "an older generated document").unwrap();
        let request = crate::model::chat::directory::DirectoryRequest::new(
            measured.clone(),
            String::new(),
            "Explain this project".into(),
        );
        assert_eq!(
            model.chat_document_begin_directory(request),
            CommandOutcome::Ok
        );
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !model.poll_document() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let document = model.chat_document().expect("a draft");
        assert_eq!(document.stage, DocumentStage::Review);
        // The review names the folder-derived output and says what was measured.
        assert_eq!(document.destination(), measured.join("project.md"));
        assert!(
            document
                .survey
                .as_deref()
                .is_some_and(|note| note.contains("inventory.file.read")),
            "survey note: {:?}",
            document.survey
        );
        // Nothing has been written yet.
        assert!(!document.destination().exists());
        // The saved document carries the application's own provenance section.
        assert_eq!(
            model.chat_document_create(CollisionChoice::Skip),
            CommandOutcome::Ok
        );
        let written = std::fs::read_to_string(measured.join("project.md")).unwrap();
        assert!(written.contains("## Sources"), "{written}");
        assert!(written.contains("README.md"), "{written}");
        // And it did not ingest its own earlier output.
        assert!(
            !written.contains("an older generated document"),
            "a generated document must not re-enter its own sources: {written}"
        );
        // The sources are untouched.
        assert_eq!(
            std::fs::read_to_string(measured.join("README.md")).unwrap(),
            "# Project\nA tool.\n"
        );
    }

    #[test]
    fn a_folder_document_needs_an_objective_and_a_measurable_folder() {
        let (_profile, dir, mut model, _seen) = model_with_sources(&[("alpha.log", "ALPHA\n")]);
        let measured = dir.path().join("project");
        output_directory(&measured);
        let empty_objective = crate::model::chat::directory::DirectoryRequest::new(
            measured.clone(),
            "x.md".into(),
            "   ".into(),
        );
        assert!(matches!(
            model.chat_document_begin_directory(empty_objective),
            CommandOutcome::Failed(_)
        ));
        assert!(model.chat_document().is_none());
        let missing = crate::model::chat::directory::DirectoryRequest::new(
            measured.join("absent"),
            "x.md".into(),
            "Explain this".into(),
        );
        assert!(matches!(
            model.chat_document_begin_directory(missing),
            CommandOutcome::Failed(_)
        ));
        assert!(model.chat_document().is_none());
    }

    #[test]
    fn skipping_never_touches_the_existing_file() {
        let (_profile, _dir, mut model, out) = analysis_then_draft();
        let existing = out.join("report.md");
        reviewed_draft_over(&mut model, &out, &existing);
        assert_eq!(
            model.chat_document_create(CollisionChoice::Skip),
            CommandOutcome::Ok
        );
        assert_eq!(std::fs::read(&existing).unwrap(), b"keep me");
        assert!(model.chat_document().is_some(), "the draft is kept");
        assert!(!out.join("report.md.backup").exists());
    }

    #[test]
    fn a_reviewed_overwrite_replaces_the_document_and_keeps_a_verified_backup() {
        let (_profile, _dir, mut model, out) = analysis_then_draft();
        let existing = out.join("report.md");
        reviewed_draft_over(&mut model, &out, &existing);
        assert_eq!(
            model.chat_document_create(CollisionChoice::Overwrite),
            CommandOutcome::Ok
        );
        // The reviewed file is gone from the destination and preserved beside it.
        assert_ne!(std::fs::read(&existing).unwrap(), b"keep me");
        let backup = out.join("report.md.backup");
        assert_eq!(std::fs::read(&backup).unwrap(), b"keep me");
        assert!(matches!(
            model.chat_document().map(|draft| draft.stage.clone()),
            Some(DocumentStage::Created(_))
        ));
        assert!(model.last_error.is_none(), "{:?}", model.last_error);
    }

    #[test]
    fn an_overwrite_is_refused_when_the_destination_changed_after_the_review() {
        let (_profile, _dir, mut model, out) = analysis_then_draft();
        let existing = out.join("report.md");
        reviewed_draft_over(&mut model, &out, &existing);
        // A same-length rewrite is what a metadata-only check would miss.
        std::fs::write(&existing, b"KEEP ME").unwrap();
        assert!(matches!(
            model.chat_document_create(CollisionChoice::Overwrite),
            CommandOutcome::Failed(_)
        ));
        assert_eq!(std::fs::read(&existing).unwrap(), b"KEEP ME");
        assert!(
            !out.join("report.md.backup").exists(),
            "a refused replacement writes no backup"
        );
    }

    #[test]
    fn an_overwrite_is_refused_when_the_destination_became_a_directory() {
        let (_profile, _dir, mut model, out) = analysis_then_draft();
        let existing = out.join("report.md");
        reviewed_draft_over(&mut model, &out, &existing);
        std::fs::remove_file(&existing).unwrap();
        std::fs::create_dir(&existing).unwrap();
        assert!(matches!(
            model.chat_document_create(CollisionChoice::Overwrite),
            CommandOutcome::Failed(_)
        ));
        assert!(existing.is_dir(), "the directory survives");
        assert!(!out.join("report.md.backup").exists());
    }

    #[test]
    fn a_second_reviewed_overwrite_never_loses_an_earlier_backup() {
        let (_profile, _dir, mut model, out) = analysis_then_draft();
        let existing = out.join("report.md");
        reviewed_draft_over(&mut model, &out, &existing);
        assert_eq!(
            model.chat_document_create(CollisionChoice::Overwrite),
            CommandOutcome::Ok
        );
        let first = std::fs::read(out.join("report.md.backup")).unwrap();
        // A second draft over the now-existing document keeps the first backup intact.
        let replacement = out.join("report.md");
        let second = std::fs::read(&replacement).unwrap();
        model.chat_document_cancel();
        assert_eq!(
            model.chat_document_begin(&out, "report.md", "Write it again"),
            CommandOutcome::Ok
        );
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !model.poll_document() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(
            model.chat_document_create(CollisionChoice::Overwrite),
            CommandOutcome::Ok
        );
        assert_eq!(std::fs::read(out.join("report.md.backup")).unwrap(), first);
        assert_eq!(
            std::fs::read(out.join("report.md_1.backup")).unwrap(),
            second
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_that_others_can_write_names_the_problem_and_the_next_step() {
        use std::os::unix::fs::PermissionsExt;
        let (_profile, _dir, mut model, out) = analysis_then_draft();
        std::fs::set_permissions(&out, std::fs::Permissions::from_mode(0o770)).unwrap();
        let outcome = model.chat_document_begin(&out, "report.md", "Write one report");
        assert!(matches!(outcome, CommandOutcome::Failed(_)), "{outcome:?}");
        assert!(model.chat_document().is_none(), "nothing was composed");
        let message = model.last_error.clone().unwrap_or_default();
        // The refusal is the localized key the surface resolves, not a platform sentence.
        assert!(
            message.contains("artifact.placement.group_writable"),
            "message: {message}"
        );
    }

    #[test]
    fn composing_without_analyzed_sources_is_refused() {
        let (profile, mut model, _seen) = super::super::tests::local_tool_model(vec!["x"]);
        model.chat().input = "Write a report".into();
        assert!(matches!(
            model.chat_document_begin(profile.path(), "report.md", "Write one report"),
            CommandOutcome::Failed(_)
        ));
        assert!(model.chat_document().is_none());
    }
}
