//! Reviewed disclosure for one file-analysis objective and its continuations.

use super::{CommandOutcome, Model, Pin, ProgressiveSession, Side, Speaker, TurnSelection};
use rc_core::ai_configuration::ChatPreference;
use rc_core::providers::{ProviderConnection, ResolvedModel, normalize_base_url, resolve};
use rc_core::workspace::Workspace;
use rc_llm::{ChatReply, ChatRequest, LlmError, Provider, StreamControl, StreamEvent};
use rc_network::egress::{InferenceAccess, LogicalDestination};
use rc_runtime::analysis_sources::SourceId;
use std::sync::Arc;

mod composer;
mod workspace;
use workspace::WorkspaceVersion;

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Target {
    pub connection: ProviderConnection,
    pub model: String,
    pub resolved: Option<ResolvedModel>,
    pub destination: LogicalDestination,
}

impl Target {
    fn label(&self) -> String {
        format!(
            "{} · {} · {}",
            crate::model::chat_recovery::connection_label(&self.connection),
            self.model,
            self.destination.normalized()
        )
    }
}

pub(super) struct Review {
    target: Target,
    sources: Vec<SourceId>,
    input: String,
    workspace: Option<(Workspace, WorkspaceReview)>,
    composer: Option<ComposerReview>,
    /// Original-source remote analysis may include the authorized transcript in the
    /// single reviewed whole-source request; workspace/composer scopes keep their old
    /// no-history boundary unless explicitly designed later.
    include_history: bool,
    history_digest: u64,
    history_messages: u64,
    history_tokens: u64,
}

#[derive(Clone, Copy)]
struct ComposerReview {
    placement: Option<Side>,
}

enum WorkspaceReview {
    Complete(String),
    Ranges {
        digests: Vec<String>,
        resume: bool,
        edits: bool,
    },
}

pub(super) enum DisclosurePreflight {
    Outcome(CommandOutcome),
    WorkspaceRanges,
}

pub(crate) struct RemoteRun {
    pub target: Target,
    pub access: InferenceAccess,
    pub workspace_prompt: Option<String>,
    pub workspace_versions: Option<Vec<WorkspaceVersion>>,
    pub workspace_edits: bool,
    pub include_history: bool,
    composer: Option<ComposerReview>,
    /// Present when this run was reviewed for a project folder rather than one turn.
    pub project: Option<ProjectRemoteScope>,
}

/// The folder a project-scoped reviewed run may work in.
#[derive(Clone, Debug)]
pub(crate) struct ProjectRemoteScope {
    pub root: std::path::PathBuf,
}

impl RemoteRun {
    /// A reviewed run for a project folder: the owner approved this destination and this root.
    ///
    /// It carries no per-turn prompt or source list. The project's grant confines every tool
    /// operation, and the reviewed backend refuses a different resolved model, so the run cannot
    /// silently grow into an ordinary remote conversation.
    pub(crate) fn project(
        target: Target,
        access: InferenceAccess,
        root: std::path::PathBuf,
    ) -> Self {
        Self {
            target,
            access,
            workspace_prompt: None,
            workspace_versions: None,
            workspace_edits: false,
            include_history: false,
            composer: None,
            project: Some(ProjectRemoteScope { root }),
        }
    }

    pub(super) fn composer_binding(&self) -> Option<Pin> {
        self.composer?;
        if let Some(resolved) = &self.target.resolved {
            return Some(Pin::routed(resolved, false));
        }
        rc_core::generation::GenerationBinding::new(
            None,
            self.target.connection.kind.label(),
            &self.target.connection.base_url,
            &self.target.model,
        )
        .ok()
        .map(Pin::Direct)
    }
}

/// Keeps the existing routed dispatcher and quota ledger on the reviewed binding.
pub(super) struct ReviewedBackend {
    pub run: Arc<RemoteRun>,
    pub provider: Arc<dyn Provider>,
}

impl rc_runtime::Backend for ReviewedBackend {
    fn chat(&self, resolved: &ResolvedModel, request: &ChatRequest) -> Result<ChatReply, LlmError> {
        self.chat_stream(resolved, request, &StreamControl::default(), &mut |_| {})
    }

    fn chat_stream(
        &self,
        resolved: &ResolvedModel,
        request: &ChatRequest,
        control: &StreamControl,
        on_event: &mut dyn FnMut(StreamEvent<'_>),
    ) -> Result<ChatReply, LlmError> {
        if self.run.target.resolved.as_ref() != Some(resolved) {
            return Err(LlmError::new(
                "routed model differs from reviewed inference scope",
            ));
        }
        self.provider
            .chat_reviewed(&self.run.access, request, control, on_event)
    }
}

/// Exchanges one reviewed analysis may make before the owner must approve it again.
///
/// The broker enforces this count per exchange; the review sentence states the same
/// number rather than a hand-copied one.
pub(super) const REVIEW_EXCHANGES: u64 = 128;

/// A cloud name is a reason to require disclosure consent, never proof of local weights.
pub(super) fn cloud_label(model: &str) -> bool {
    let model = model.to_ascii_lowercase();
    model.ends_with(":cloud") || model.ends_with("-cloud")
}

fn local_binding(resolved: &ResolvedModel) -> bool {
    resolved.local
        && super::generation::is_loopback(resolved)
        && !cloud_label(&resolved.provider_model)
}

fn local_context_refused(
    decision: &rc_core::routing::Decision,
    catalogue: &rc_core::model_catalog::ModelCatalog,
) -> bool {
    let rc_core::routing::Decision::Unavailable { skipped, .. } = decision else {
        return false;
    };
    skipped.iter().any(|entry| {
        matches!(
            entry.reason,
            rc_core::admission::Refusal::ContextTooSmall { .. }
        ) && resolve(catalogue, &entry.model_id).is_ok_and(|model| local_binding(&model))
    })
}

fn context_refused(decision: &rc_core::routing::Decision) -> bool {
    let rc_core::routing::Decision::Unavailable { skipped, .. } = decision else {
        return false;
    };
    skipped.iter().any(|entry| {
        matches!(
            entry.reason,
            rc_core::admission::Refusal::ContextTooSmall { .. }
        )
    })
}

impl Model {
    pub(super) fn remote_originals_current(&self) -> bool {
        let snapshot = self.chat_session.sources.snapshot();
        let now = chrono::Utc::now().timestamp();
        !snapshot.is_empty()
            && snapshot.len() == self.chat_session.sources.len()
            && snapshot
                .sources()
                .iter()
                .all(|source| source.handle.validate(&self.policy, now).is_ok())
    }

    /// The reviewed-remote binding for one catalogue choice, or the reason it cannot be one.
    ///
    /// The refusal is a locale key so that the availability decision and the sentence the
    /// owner reads come from the same conditions instead of drifting apart.
    fn remote_decision(&self, id: Option<&str>) -> Result<Target, &'static str> {
        self.disclosure_target(id, &self.settings.agent.model)
    }

    pub(crate) fn disclosure_target(
        &self,
        id: Option<&str>,
        legacy_model: &str,
    ) -> Result<Target, &'static str> {
        let settings = &self.settings.agent;
        let (mut connection, model, resolved) = if let Some(id) = id {
            let catalogue = rc_core::ai_configuration::effective_chat_catalogue(
                settings,
                &settings.model_catalog,
            );
            // The binding is marked as a reviewed disclosure; the catalogue keeps the locality it
            // derived, so a later ordinary request is not silently reclassified by this decision.
            let resolved = resolve(&catalogue, id)
                .map_err(|_| "ai.remote.need_catalog")?
                .as_reviewed_remote();
            let connection = catalogue
                .connections
                .iter()
                .find(|item| item.id == resolved.connection_id)
                .ok_or("ai.remote.need_connection")?
                .clone();
            (connection, resolved.provider_model.clone(), Some(resolved))
        } else {
            let mut connection = ProviderConnection::new("default", &settings.provider_url);
            connection.kind = rc_core::providers::ProviderKind::parse(&settings.provider_kind)
                .ok_or("ai.remote.need_connection")?;
            (connection, legacy_model.to_owned(), None)
        };
        connection.base_url =
            normalize_base_url(&connection.base_url).map_err(|_| "ai.remote.need_connection")?;
        if model.trim().is_empty() {
            return Err("ai.remote.need_model");
        }
        // A loopback server can forward inference. A failed local-weight check
        // may therefore lead to explicit consent even for an unfamiliar alias;
        // it must never be treated as proof of local execution.
        let destination = rc_llm::inference_destination(connection.kind, &connection.base_url)
            .map_err(|_| "ai.remote.need_connection")?;
        if !destination.is_tls() && !destination.host().is_localhost() {
            return Err("ai.remote.need_https");
        }
        Ok(Target {
            connection,
            model,
            resolved,
            destination,
        })
    }

    fn disclosure_failed(&mut self, message: String) -> CommandOutcome {
        self.report_error(&message);
        CommandOutcome::Failed(message)
    }

    /// Approve inference for a project the owner has just reviewed.
    ///
    /// The folder grant and this approval are separate facts: the grant confines tool operations to
    /// the reviewed root, while this gives the reviewed destination and model permission to receive
    /// the work. It is bound to the exact target the dialog showed; a later endpoint or model change
    /// fails `remote_target_current` and the project refuses the turn instead of reusing it.
    pub(crate) fn approve_project_remote(
        &mut self,
        pin: &Pin,
        root: &std::path::Path,
    ) -> Result<std::sync::Arc<RemoteRun>, String> {
        let (id, legacy) = match pin {
            Pin::Routed { id, .. } => (Some(id.as_str()), String::new()),
            Pin::Direct(binding) => (None, binding.name().to_owned()),
        };
        let target = self
            .disclosure_target(id, &legacy)
            .map_err(|key| self.t(key))?;
        let access = self
            .egress_broker()
            .approve_inference(target.destination.clone(), &target.model, REVIEW_EXCHANGES)
            .map_err(|error| error.to_string())?;
        Ok(std::sync::Arc::new(RemoteRun::project(
            target,
            access,
            root.to_path_buf(),
        )))
    }

    pub(super) fn remote_target(&self, id: Option<&str>) -> Option<Target> {
        self.remote_decision(id).ok()
    }

    /// Why no reviewed remote send can be offered, in the owner's language.
    ///
    /// `None` means at least one reviewed target is available, so the interface must
    /// offer it instead of explaining its absence.
    pub(crate) fn chat_remote_unavailable(&self) -> Option<String> {
        let settings = &self.settings.agent;
        let ids: Vec<Option<&str>> = if self.routing_enabled() {
            settings
                .model_catalog
                .models
                .iter()
                .map(|model| Some(model.id.as_str()))
                .collect()
        } else {
            vec![None]
        };
        let mut reasons = Vec::new();
        for id in &ids {
            match self.remote_decision(*id) {
                Ok(_) => return None,
                Err(key) => reasons.push(key),
            }
        }
        // Name the obstacle the owner can actually act on, most specific first.
        let key = [
            "ai.remote.need_https",
            "ai.remote.need_model",
            "ai.remote.need_connection",
        ]
        .into_iter()
        .find(|candidate| reasons.contains(candidate))
        .unwrap_or("ai.remote.need_catalog");
        Some(self.t(key))
    }

    #[cfg(test)]
    pub(crate) fn chat_remote_targets(&self) -> Vec<(Option<String>, String)> {
        let ids = if self.routing_enabled() {
            self.settings
                .agent
                .model_catalog
                .models
                .iter()
                .map(|model| Some(model.id.clone()))
                .collect()
        } else {
            vec![None]
        };
        ids.into_iter()
            .filter_map(|id| {
                let target = self.remote_target(id.as_deref())?;
                Some((id, target.label()))
            })
            .collect()
    }

    /// Decide whether the normal Send action needs a disclosure review. This
    /// uses configured bindings/route admission only; it performs no inference.
    pub(super) fn automatic_remote_review(
        &mut self,
        input: &str,
        workspace_prompt: Option<&str>,
        local_only: bool,
        pin: Option<&Pin>,
    ) -> Option<DisclosurePreflight> {
        if self.chat_session.has_clipboard_draft()
            || (!self.chat_session.read_original && workspace_prompt.is_none())
        {
            return None;
        }
        if local_only {
            let prompt = workspace_prompt?;
            if !self.routing_enabled() || matches!(pin, Some(Pin::Direct(_))) {
                return None;
            }
            let messages = [
                rc_llm::Message::system(super::chat_system_instruction(
                    &self.chat_session.system,
                    false,
                    true,
                )),
                rc_llm::Message::user(prompt),
            ];
            let tokens = rc_runtime::chat_context::framed_prompt_tokens(&messages);
            let mut work = super::routed_chat_workload(tokens, false, false, false);
            let catalogue = self.effective_catalogue();
            let ledger = self.load_quota_ledger().ok()?;
            let decision = self
                .choose_routed_chat(&catalogue, &ledger, &mut work, false, false, pin)
                .ok()?;
            return local_context_refused(&decision, &catalogue)
                .then_some(DisclosurePreflight::WorkspaceRanges);
        }
        let id = if self.routing_enabled() {
            let agent = &self.settings.agent;
            let catalogue =
                rc_core::ai_configuration::effective_chat_catalogue(agent, &agent.model_catalog);
            let messages = [
                rc_llm::Message::system(super::chat_system_instruction(
                    "",
                    true,
                    workspace_prompt.is_some(),
                )),
                rc_llm::Message::user(workspace_prompt.unwrap_or(input)),
            ];
            let prompt_tokens = if workspace_prompt.is_some() {
                rc_runtime::chat_context::framed_prompt_tokens(&messages)
            } else {
                super::estimate_prompt_tokens(&messages)
            };
            let original = self.chat_session.read_original;
            let mut workload = super::routed_chat_workload(prompt_tokens, original, original, true);
            let ledger = self.quota_ledger().ok()??;
            let decision = self
                .choose_routed_chat(&catalogue, &ledger, &mut workload, original, true, None)
                .ok()?;
            let Some(id) = decision.model_id() else {
                if workspace_prompt.is_some() {
                    if context_refused(&decision) {
                        return Some(DisclosurePreflight::WorkspaceRanges);
                    }
                    let message = self.routing_decision_message(&decision);
                    self.report_error(&message);
                    return Some(DisclosurePreflight::Outcome(CommandOutcome::Failed(
                        message,
                    )));
                }
                return None;
            };
            let resolved = resolve(&catalogue, id).ok()?;
            if local_binding(&resolved) {
                if let Some(prompt) = workspace_prompt {
                    let messages = [
                        rc_llm::Message::system(super::chat_system_instruction(
                            &self.chat_session.system,
                            false,
                            true,
                        )),
                        rc_llm::Message::user(prompt),
                    ];
                    let tokens = rc_runtime::chat_context::framed_prompt_tokens(&messages);
                    let mut local = super::routed_chat_workload(tokens, false, false, false);
                    let local = self
                        .choose_routed_chat(&catalogue, &ledger, &mut local, false, false, None)
                        .ok()?;
                    if local_context_refused(&local, &catalogue) {
                        return Some(DisclosurePreflight::WorkspaceRanges);
                    }
                }
                return None;
            }
            Some(id.to_owned())
        } else {
            let agent = &self.settings.agent;
            let connection = ProviderConnection::new("default", &agent.provider_url);
            if connection.looks_local() && !cloud_label(&agent.model) {
                return None;
            }
            None
        };
        // A known remote choice is never silently replaced by a different model.
        Some(DisclosurePreflight::Outcome(
            self.prepare_remote_review(id.as_deref(), workspace_prompt),
        ))
    }

    pub(crate) fn chat_begin_remote_review(&mut self, id: Option<&str>) -> CommandOutcome {
        self.prepare_remote_review(id, None)
    }

    pub(super) fn automatic_workspace_range_review(
        &mut self,
        input: &str,
        edits: bool,
    ) -> Option<CommandOutcome> {
        if !self.routing_enabled() {
            let agent = &self.settings.agent;
            if ProviderConnection::new("workspace", &agent.provider_url).looks_local()
                && !cloud_label(&agent.model)
            {
                return None;
            }
            return Some(self.offer_workspace_range_review(None, input, false, edits));
        }
        let id = self.workspace_range_route(input, edits)?;
        let agent = &self.settings.agent;
        let catalogue =
            rc_core::ai_configuration::effective_chat_catalogue(agent, &agent.model_catalog);
        if resolve(&catalogue, &id).is_ok_and(|model| local_binding(&model)) {
            return None;
        }
        Some(self.offer_workspace_range_review(Some(&id), input, false, edits))
    }

    fn workspace_range_route(&mut self, input: &str, edits: bool) -> Option<String> {
        let agent = &self.settings.agent;
        let catalogue =
            rc_core::ai_configuration::effective_chat_catalogue(agent, &agent.model_catalog);
        let messages = [
            rc_llm::Message::system(if edits {
                super::workspace_edit_instruction("", true)
            } else {
                super::workspace_range_instruction("", true)
            }),
            rc_llm::Message::user(input),
        ];
        let tokens = rc_runtime::chat_context::framed_prompt_tokens(&messages);
        let mut workload = super::routed_chat_workload(tokens, true, true, true);
        let ledger = self.quota_ledger().ok()??;
        self.choose_routed_chat(&catalogue, &ledger, &mut workload, true, true, None)
            .ok()?
            .model_id()
            .map(str::to_owned)
    }

    pub(super) fn offer_workspace_range_review(
        &mut self,
        id: Option<&str>,
        input: &str,
        resume: bool,
        edits: bool,
    ) -> CommandOutcome {
        let target = match self.remote_decision(id) {
            Ok(target) => target,
            Err(key) => return self.disclosure_failed(self.t(key)),
        };
        self.prepare_range_review(target, input, resume, edits, None)
    }

    fn prepare_range_review(
        &mut self,
        target: Target,
        input: &str,
        resume: bool,
        edits: bool,
        composer: Option<ComposerReview>,
    ) -> CommandOutcome {
        if !super::workspace_checkpoint::supported() {
            return self.disclosure_failed(self.t("workspace.progressive_local_only"));
        }
        let Some(workspace) = self.workspace().cloned() else {
            return self.remote_scope_error();
        };
        let digests = match self.remote_workspace_versions(&workspace, false) {
            Ok(versions) => versions
                .into_iter()
                .map(|version| version.digest)
                .collect::<Vec<_>>(),
            Err(message) => {
                self.report_error(&message);
                return CommandOutcome::Failed(message);
            }
        };
        if resume
            && !self
                .chat_session
                .workspace_checkpoint
                .as_ref()
                .is_some_and(|checkpoint| checkpoint.matches_versions(&digests))
        {
            return self.remote_scope_error();
        }
        self.chat_session.pending_consent = None;
        self.chat_session.pending_remote = Some(Review {
            target,
            sources: Vec::new(),
            input: input.to_owned(),
            workspace: Some((
                workspace,
                WorkspaceReview::Ranges {
                    digests,
                    resume,
                    edits,
                },
            )),
            composer,
            include_history: false,
            history_digest: 0,
            history_messages: 0,
            history_tokens: 0,
        });
        CommandOutcome::Ok
    }

    pub(super) fn review_workspace_continuation(
        &mut self,
        progress: &ProgressiveSession,
    ) -> Option<CommandOutcome> {
        let saved = self
            .chat_session
            .workspace_checkpoint
            .as_ref()?
            .remote_selection()?;
        if progress
            .remote
            .as_ref()
            .is_some_and(|run| run.access.can_continue() && self.remote_target_current(&run.target))
        {
            return None;
        }
        if let Some(run) = &progress.remote
            && let Some(composer) = run.composer
        {
            if !self.remote_target_current(&run.target) {
                return Some(self.remote_scope_error());
            }
            return Some(self.prepare_range_review(
                run.target.clone(),
                &progress.objective,
                true,
                progress.edits,
                Some(composer),
            ));
        }
        if let Some(pin) = self
            .chat_session
            .workspace_checkpoint
            .as_ref()
            .and_then(|checkpoint| checkpoint.remote_binding())
        {
            let target = match pin {
                Pin::Routed { id, binding, .. } => {
                    self.disclosure_target(Some(id), "").ok().filter(|target| {
                        target.resolved.as_ref().is_some_and(|resolved| {
                            rc_core::generation::GenerationBinding::routed(resolved) == *binding
                        })
                    })
                }
                Pin::Direct(binding) => self
                    .scoped_legacy_target(binding.name(), Some(binding))
                    .ok(),
            };
            let Some(target) = target else {
                return Some(self.remote_scope_error());
            };
            return Some(self.prepare_range_review(
                target,
                &progress.objective,
                true,
                progress.edits,
                Some(ComposerReview { placement: None }),
            ));
        }
        let id = if self.routing_enabled() {
            let preferred = progress
                .remote
                .as_ref()
                .and_then(|run| run.target.resolved.as_ref())
                .map(|model| model.model_id.clone())
                .or_else(|| saved.map(str::to_owned));
            preferred
                .filter(|id| self.remote_target(Some(id)).is_some())
                .or_else(|| self.workspace_range_route(&progress.objective, progress.edits))
        } else {
            None
        };
        Some(self.offer_workspace_range_review(
            id.as_deref(),
            &progress.objective,
            true,
            progress.edits,
        ))
    }

    fn prepare_remote_review(
        &mut self,
        id: Option<&str>,
        workspace_prompt: Option<&str>,
    ) -> CommandOutcome {
        let workspace_mode = self.has_workspace()
            && !self.chat_session.context_free
            && !self.chat_session.read_original;
        if self.chat_is_running()
            || (!self.chat_session.read_original && !workspace_mode)
            || self.chat_session.has_clipboard_draft()
        {
            return CommandOutcome::None;
        }
        let input = self.chat_session.input.trim().to_owned();
        let sources = self.chat_session.sources.active_ids();
        if input.is_empty()
            || (!workspace_mode
                && (sources.is_empty() || sources.len() != self.chat_session.sources.len()))
        {
            return self.remote_scope_error();
        }
        let target = match self.remote_decision(id) {
            Ok(target) => target,
            Err(key) => {
                let message = self.t(key);
                self.report_error(&message);
                return CommandOutcome::Failed(message);
            }
        };
        let workspace = if workspace_mode {
            let Some(workspace) = self.workspace().cloned() else {
                return self.remote_scope_error();
            };
            match workspace_prompt.map_or_else(
                || self.workspace_review_prompt(&workspace, &input),
                |prompt| Ok(Some(prompt.to_owned())),
            ) {
                Ok(Some(prompt)) => Some((workspace, WorkspaceReview::Complete(prompt))),
                Ok(None) => return self.offer_workspace_range_review(id, &input, false, false),
                Err(message) => {
                    self.report_error(&message);
                    return CommandOutcome::Failed(message);
                }
            }
        } else {
            None
        };
        let include_history = !workspace_mode && !input.is_empty() && !sources.is_empty();
        let (history_digest, history_messages, history_tokens) = if include_history {
            self.remote_history_snapshot()
        } else {
            (0, 0, 0)
        };
        self.chat_session.pending_consent = None;
        self.chat_session.pending_remote = Some(Review {
            target,
            sources,
            input,
            workspace,
            composer: None,
            include_history,
            history_digest,
            history_messages,
            history_tokens,
        });
        CommandOutcome::Ok
    }

    /// Extracted text volume of one pinned document container, when its format reports it.
    ///
    /// A compressed container's on-disk bytes are a poor approval bound: a small DOCX can
    /// extract to a large amount of text. The review opens the authorized target through the
    /// same viewer reader and reports its extracted volume; PDF (on-demand extraction) stays
    /// unknown until read so its container bound remains conservative.
    fn source_extracted_volume(
        &self,
        source: &rc_runtime::analysis_sources::AnalysisSource,
    ) -> Option<u64> {
        let target = source.target()?;
        let now = chrono::Utc::now().timestamp();
        let format =
            crate::model::toolchat::captured_document_format(target, &self.policy, now).ok()??;
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let document = rc_viewer::Document::open(target.path(), format, &cancel).ok()?;
        if let Some(bytes) = document.text_bytes() {
            return Some(bytes);
        }
        if format != rc_viewer::DocumentFormat::Pdf {
            return None;
        }
        // PDF reports no ready text volume until pages are extracted. Do the
        // bounded extraction once at explicit review time so the preview and
        // approved request budget use real extracted text, not compressed/container
        // bytes. A textless or incomplete extraction returns None (never zero as if
        // the document were empty), keeping the conservative fallback.
        let units = document.units();
        if units == 0 {
            return None;
        }
        let extraction = document.extract(1, units, &cancel).ok()?;
        if !extraction.coverage.complete() || extraction.blocks.len() as u32 != units {
            return None;
        }
        let bytes = extraction
            .blocks
            .iter()
            .filter(|block| block.content == rc_viewer::Content::Text)
            .map(|block| block.text.len() as u64)
            .fold(0u64, u64::saturating_add);
        if bytes == 0 || bytes > rc_core::original_text::MAX_ANALYSIS_SOURCE_BYTES as u64 {
            return None;
        }
        Some(bytes)
    }

    fn remote_history_snapshot(&self) -> (u64, u64, u64) {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        let mut messages = 0u64;
        let mut tokens = 0u64;
        for line in &self.chat_session.lines {
            if line.text.is_empty() || line.streaming {
                continue;
            }
            match line.speaker {
                Speaker::User | Speaker::Model => {
                    messages = messages.saturating_add(1);
                    tokens = tokens.saturating_add(
                        rc_runtime::context_budget::estimate_text_tokens(&line.text),
                    );
                    let speaker = match line.speaker {
                        Speaker::User => 0u8,
                        Speaker::Model => 1u8,
                        Speaker::System => 2u8,
                    };
                    speaker.hash(&mut hasher);
                    line.text.hash(&mut hasher);
                }
                Speaker::System => {}
            }
        }
        (hasher.finish(), messages, tokens)
    }

    fn remote_request_size_bound(&self, review: &Review) -> usize {
        let mut bytes = 32 * 1024usize;
        bytes = bytes.saturating_add(review.input.len().saturating_mul(6));
        if let Some((workspace, _)) = &review.workspace {
            for file in &workspace.files {
                if let Ok(metadata) = std::fs::metadata(&file.copy) {
                    bytes = bytes.saturating_add(
                        usize::try_from(metadata.len())
                            .unwrap_or(usize::MAX)
                            .saturating_mul(6),
                    );
                }
            }
            if let Some((_, WorkspaceReview::Complete(prompt))) = &review.workspace {
                bytes = bytes.saturating_add(prompt.len().saturating_mul(6));
            }
        }
        for source in self.chat_session.sources.sources() {
            if review.sources.contains(&source.id())
                && let Ok(metadata) = std::fs::metadata(source.path())
            {
                let disk = usize::try_from(metadata.len()).unwrap_or(usize::MAX);
                let extracted = self
                    .source_extracted_volume(source)
                    .and_then(|bytes| usize::try_from(bytes).ok())
                    .unwrap_or(0);
                bytes = bytes.saturating_add(disk.max(extracted).saturating_mul(6));
            }
        }
        if review.include_history {
            for line in &self.chat_session.lines {
                if !line.text.is_empty() && !line.streaming {
                    bytes = bytes.saturating_add(line.text.len().saturating_mul(6));
                }
            }
        }
        bytes.clamp(
            rc_network::egress::INFERENCE_REQUEST_BYTES,
            rc_network::egress::INFERENCE_MAX_REQUEST_BYTES,
        )
    }

    pub(crate) fn chat_remote_review(&self) -> Option<String> {
        let review = self.chat_session.pending_remote.as_ref()?;
        if review.composer.is_some() && review.workspace.is_none() && review.sources.is_empty() {
            return Some(self.tf(
                "ai.chat.remote_text_review",
                &[
                    ("target", &review.target.label()),
                    ("question", &review.input),
                ],
            ));
        }
        let sources = if let Some((workspace, _)) = &review.workspace {
            workspace
                .files
                .iter()
                .map(|file| file.relative.clone())
                .collect::<Vec<_>>()
                .join("\n")
        } else {
            self.chat_session
                .sources
                .sources()
                .iter()
                .filter(|source| review.sources.contains(&source.id()))
                .map(|source| source.path().display().to_string())
                .collect::<Vec<_>>()
                .join("\n")
        };
        let mut text = self.strings.format(
            "ai.remote.review",
            &[
                ("target", &review.target.label()),
                ("sources", &sources),
                ("question", &review.input),
                (
                    "minutes",
                    &(rc_network::egress::INFERENCE_GRANT_SECONDS / 60).to_string(),
                ),
                (
                    "exchanges",
                    &if matches!(review.workspace, Some((_, WorkspaceReview::Complete(_)))) {
                        1
                    } else {
                        REVIEW_EXCHANGES
                    }
                    .to_string(),
                ),
            ],
        );
        let source_count = if let Some((workspace, _)) = &review.workspace {
            workspace.files.len()
        } else {
            review.sources.len()
        };
        let source_bytes = if let Some((workspace, _)) = &review.workspace {
            workspace
                .files
                .iter()
                .filter_map(|file| std::fs::metadata(&file.copy).ok())
                .map(|metadata| metadata.len())
                .fold(0u64, u64::saturating_add)
        } else {
            self.chat_session
                .sources
                .sources()
                .iter()
                .filter(|source| review.sources.contains(&source.id()))
                .map(|source| {
                    if let Some(extracted) = self.source_extracted_volume(source) {
                        return extracted;
                    }
                    std::fs::metadata(source.path())
                        .map(|metadata| metadata.len())
                        .unwrap_or(0)
                })
                .fold(0u64, u64::saturating_add)
        };
        let estimated_tokens = source_bytes / 3 + review.history_tokens;
        let capacity = review
            .target
            .resolved
            .as_ref()
            .and_then(|resolved| {
                self.effective_catalogue()
                    .models
                    .into_iter()
                    .find(|profile| profile.id == resolved.model_id)
                    .and_then(|profile| profile.effective_context_tokens())
            })
            .map(|tokens| tokens.to_string())
            .unwrap_or_else(|| self.t("context.unknown"));
        text.push_str("\n\n");
        text.push_str(&self.tf(
            "ai.remote.review.size",
            &[
                ("sources", &source_count.to_string()),
                ("bytes", &source_bytes.to_string()),
                ("tokens", &estimated_tokens.to_string()),
                ("capacity", &capacity),
                (
                    "request_limit",
                    &self.remote_request_size_bound(review).to_string(),
                ),
            ],
        ));
        if review.include_history {
            text.push('\n');
            text.push_str(&self.tf(
                "ai.remote.review.history",
                &[
                    ("messages", &review.history_messages.to_string()),
                    ("tokens", &review.history_tokens.to_string()),
                ],
            ));
        }
        if matches!(review.workspace, Some((_, WorkspaceReview::Ranges { .. }))) {
            text.push_str("\n\n");
            text.push_str(&self.t("ai.remote.workspace_batches"));
        }
        if matches!(
            review.workspace,
            Some((_, WorkspaceReview::Ranges { edits: true, .. }))
        ) {
            text.push_str("\n\n");
            text.push_str(&self.t("ai.remote.workspace_edits"));
        }
        if review.composer.is_some() {
            text.push_str("\n\n");
            text.push_str(&self.t("ai.chat.remote_uncertain"));
        }
        Some(text)
    }

    pub(crate) fn chat_decline_remote_review(&mut self) -> bool {
        let simple = self
            .chat_session
            .pending_remote
            .as_ref()
            .is_some_and(|review| review.composer.is_some());
        self.chat_cancel_remote_review();
        simple
    }

    pub(crate) fn chat_cancel_remote_review(&mut self) {
        self.chat_session.pending_remote = None;
    }

    pub(crate) fn chat_confirm_remote_review(&mut self) -> CommandOutcome {
        let Some(review) = self.chat_session.pending_remote.take() else {
            return CommandOutcome::None;
        };
        let resume = matches!(
            review.workspace,
            Some((_, WorkspaceReview::Ranges { resume: true, .. }))
        );
        let edits = matches!(
            review.workspace,
            Some((_, WorkspaceReview::Ranges { edits: true, .. }))
        );
        let continuation = if resume {
            self.chat_session.progressive.clone().filter(|pass| {
                pass.workspace.is_some() && pass.objective == review.input && pass.edits == edits
            })
        } else {
            None
        };
        if self.chat_is_running()
            || self.chat_session.has_clipboard_draft()
            || (if resume {
                continuation.is_none()
            } else {
                self.chat_session.input.trim() != review.input
            })
            || !self.remote_target_current(&review.target)
            || (review.composer.is_none()
                && review.target.resolved.is_none()
                && self.settings.agent.model != review.target.model)
            || (review.include_history && self.remote_history_snapshot().0 != review.history_digest)
        {
            return self.remote_scope_error();
        }
        let text_only =
            review.composer.is_some() && review.workspace.is_none() && review.sources.is_empty();
        let workspace_complete = matches!(
            review.workspace.as_ref(),
            Some((_, WorkspaceReview::Complete(_)))
        );
        let single_request = text_only || workspace_complete;
        let request_limit = if single_request || self.chat_session.read_original {
            self.remote_request_size_bound(&review)
        } else {
            rc_network::egress::INFERENCE_REQUEST_BYTES
        };
        let (workspace_prompt, workspace_versions) =
            if let Some((workspace, review_mode)) = review.workspace {
                if self.chat_session.context_free
                    || self.chat_session.read_original
                    || self.workspace() != Some(&workspace)
                {
                    return self.remote_scope_error();
                }
                match review_mode {
                    WorkspaceReview::Complete(prompt) => {
                        if self
                            .workspace_review_prompt(&workspace, &review.input)
                            .ok()
                            .flatten()
                            .as_ref()
                            != Some(&prompt)
                        {
                            return self.remote_scope_error();
                        }
                        (Some(prompt), None)
                    }
                    WorkspaceReview::Ranges { digests, .. } => {
                        let Ok(versions) = self.remote_workspace_versions(&workspace, true) else {
                            return self.remote_scope_error();
                        };
                        if versions
                            .iter()
                            .map(|version| &version.digest)
                            .ne(digests.iter())
                        {
                            return self.remote_scope_error();
                        }
                        (None, Some(versions))
                    }
                }
            } else {
                let file_mode = self.chat_session.read_original;
                let has_workspace = self.has_workspace() && !self.chat_session.context_free;
                if if text_only {
                    file_mode || has_workspace
                } else {
                    !file_mode
                        || self.chat_session.sources.active_ids() != review.sources
                        || self.chat_session.sources.len() != review.sources.len()
                } {
                    return self.remote_scope_error();
                }
                (None, None)
            };
        let access = match self.egress_broker().approve_inference_with_limit(
            review.target.destination.clone(),
            &review.target.model,
            if single_request { 1 } else { REVIEW_EXCHANGES },
            request_limit,
        ) {
            Ok(access) => access,
            Err(error) => {
                let message = error.to_string();
                self.report_error(&message);
                return CommandOutcome::Failed(message);
            }
        };
        if let Some(old) = continuation.as_ref().and_then(|pass| pass.remote.as_ref()) {
            old.access.revoke();
        }
        let owner_pin = match self.chat_preference(true).cloned() {
            Some(ChatPreference::Manual {
                id,
                binding,
                fallback,
            }) if binding.connection().is_some() => Some(Pin::Routed {
                id,
                binding,
                fallback,
            }),
            _ => None,
        };
        self.chat_send_request(
            review.composer.and_then(|composer| composer.placement),
            review.input,
            continuation.map(|pass| (pass, super::AnalysisOperation::Read)),
            true,
            Some(Arc::new(RemoteRun {
                target: review.target,
                access,
                workspace_prompt,
                workspace_versions,
                workspace_edits: edits,
                include_history: review.include_history,
                composer: review.composer,
                project: None,
            })),
            TurnSelection {
                pin: owner_pin,
                ..Default::default()
            },
        )
    }

    pub(super) fn remote_target_current(&self, target: &Target) -> bool {
        let id = target.resolved.as_ref().map(|item| item.model_id.as_str());
        // Compare identity and the locality decision, not the evidence's provenance: a fresh look at the
        // same model must not read as a different provider (see `ResolvedModel::same_binding`).
        self.disclosure_target(id, &target.model)
            .is_ok_and(|current| {
                current.model == target.model
                    && current.connection == target.connection
                    && current.destination == target.destination
                    && match (&current.resolved, &target.resolved) {
                        (None, None) => true,
                        (Some(a), Some(b)) => a.same_binding(b),
                        _ => false,
                    }
            })
    }

    pub(super) fn remote_scope_error(&mut self) -> CommandOutcome {
        let message = self.t("ai.remote.scope_changed");
        self.report_error(&message);
        CommandOutcome::Failed(message)
    }

    pub(crate) fn chat_remote_destination(&self) -> Option<String> {
        self.chat_session
            .progressive
            .as_ref()?
            .remote
            .as_ref()
            .map(|run| run.target.label())
    }

    pub(crate) fn chat_revoke_remote(&mut self) {
        self.chat_cancel_remote_review();
        if let Some(remote) = self
            .chat_session
            .progressive
            .as_ref()
            .and_then(|pass| pass.remote.as_ref())
        {
            let can_reopen = remote.workspace_versions.is_some() && remote.composer.is_none();
            remote.access.revoke();
            self.chat_stop();
            if !can_reopen && let Some(pass) = self.chat_session.progressive.as_mut() {
                pass.ended = true;
                pass.remote = None;
            }
        }
    }
}
