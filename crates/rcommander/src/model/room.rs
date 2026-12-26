//! The desktop room session for CHAT.2a.
//!
//! The rules live in `rc_core::chat_room`; this module owns one room for the application, builds
//! its roster from the configured model bindings and routes the composer's stable choice. It does
//! dispatches one plain provider turn for the current named respondent when that agent came from
//! the configured catalogue. It offers no tools, opens no workspace and grants no access.

use super::Model;
use crate::model::chat::Speaker;
use crate::model::chat::generation;
use rc_core::chat_room::{
    Audience, ComposerChoice, DigestEntry, Participant, ParticipantId, ParticipantKind, Room,
    RoomDigest, RoomError, RoomMessage,
};
use rc_core::compression::{
    CompressionTrigger, EconomicMode, ProfileSource, ResolvedProfile, ServiceClass,
    evaluate_compression, occupancy_percent,
};
use rc_core::generation::{GenerationBinding, GenerationTask};
use rc_core::providers::{ProviderConnection, ProviderKind};
use rc_llm::{ChatRequest, Message, Provider, StreamControl, StreamEvent};
use rc_runtime::chat_context::{WindowShare, framed_prompt_tokens};
use rc_runtime::generation_telemetry::{GenerationStats, GenerationTracker};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::Instant;

/// What one room turn actually spent inside its own binding's window.
#[derive(Clone, Debug)]
pub struct RoomTurnContext {
    pub share: WindowShare,
    /// True when older history did not fit and the projection shortened or omitted some.
    pub compacted: bool,
    pub digest_version: Option<u64>,
    pub digest_covered_through: Option<u64>,
    /// The economic-compression decision and its resolved profile, kept for inspection.
    pub compression: RoomCompression,
    /// What technical history compression changed for this turn, when it ran.
    pub technical: Option<rc_runtime::chat_context::TechnicalCompressionReport>,
}

/// What the compression policy decided for this turn, and whether technical fit also forced work.
#[derive(Clone, Debug)]
pub struct RoomCompression {
    pub mode: EconomicMode,
    pub mode_source: ProfileSource,
    pub trigger: CompressionTrigger,
    /// Occupancy after any compaction, rounded up.
    pub occupancy_percent: u8,
    pub target_percent: u8,
    /// True when the mandatory technical fit shortened history even if economic work was disabled.
    pub technical: bool,
}

/// Provider usage and timing reported when one room request finishes.
#[derive(Clone, Copy, Debug)]
pub struct RoomReplyUsage {
    pub at: Instant,
    pub input: Option<u64>,
    pub output: Option<u64>,
    pub generation: Option<std::time::Duration>,
    pub reasoning: Option<u64>,
    pub cached_input: Option<u64>,
}

/// One event from the worker thread of the current room speaker.
pub enum RoomEvent {
    /// A new version of this participant's private digest, after reference validation and save.
    Digest(Box<RoomDigest>),
    /// The projected request's window use, before any text streams.
    Context(Box<RoomTurnContext>),
    /// The actual provider request has started for this turn.
    ProviderStarted(Instant),
    /// A piece of the answer as it arrives; only the current speaker ever sends these.
    Chunk { text: String, at: Instant },
    /// Provider-supplied reasoning content: counts for speed but is not shown as an answer.
    Reasoning { characters: usize, at: Instant },
    /// Provider-reported usage for the finished request.
    ReplyUsage(RoomReplyUsage),
    /// The turn ended, with the final reply or a provider error.
    Done {
        result: Result<String, String>,
        at: Instant,
    },
}

/// One provider turn in progress for the current room speaker.
pub struct RoomJob {
    pub participant: ParticipantId,
    pub receiver: Receiver<RoomEvent>,
    /// Cancelling closes the active stream; the worker stops on its next chunk.
    pub control: StreamControl,
    /// Text streamed so far for this turn, before any final reply is committed.
    pub partial: String,
    /// Independent live speed/usage statistics for this participant's turn.
    usage: GenerationTracker,
    prompt_estimate: u64,
}

impl RoomJob {
    pub fn new(
        participant: ParticipantId,
        receiver: Receiver<RoomEvent>,
        control: StreamControl,
    ) -> Self {
        Self {
            participant,
            receiver,
            control,
            partial: String::new(),
            usage: GenerationTracker::default(),
            prompt_estimate: 0,
        }
    }
}

impl std::fmt::Debug for RoomJob {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RoomJob")
            .field("participant", &self.participant)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Default)]
pub struct RoomSession {
    pub room: Room,
    pub open: bool,
    /// The provider binding for an agent that came from the configured catalogue.
    pub(crate) bindings: HashMap<ParticipantId, GenerationBinding>,
    /// The last projected window use for each participant that has answered in this session.
    pub(crate) contexts: HashMap<ParticipantId, RoomTurnContext>,
    /// Independent generation telemetry for each participant's latest or active turn.
    pub(crate) generation_usage: HashMap<ParticipantId, GenerationStats>,
    pub job: Option<RoomJob>,
    pub notice: Option<String>,
    /// True when the room came from disk and has not been resumed or replaced.
    pub restored: bool,
    /// Exact approved transfer payload for the next dispatched room turn.
    pub(crate) approved_transfer: Option<super::transfer::ApprovedRoomTransfer>,
}

#[derive(Debug, Serialize, Deserialize)]
struct PersistedRoom {
    version: u32,
    room: Room,
}

const ROOM_VERSION: u32 = 1;

impl Model {
    /// Open the room, restoring the saved room first or building a roster from the catalogue.
    ///
    /// Only the room is persisted: participants, messages and rounds. Provider bindings are not
    /// saved as authority; on restore they are rebuilt only when the current catalogue still has
    /// exactly one matching provider and model. A restored running round never sends by itself.
    pub fn open_room(&mut self) {
        if self.room_session.is_none() {
            if let Some(room) = self.load_room() {
                let running = room
                    .round
                    .as_ref()
                    .is_some_and(|round| round.state == rc_core::chat_room::RoundState::Running);
                let bindings = self.bindings_for(&room);
                let awaiting = running || !room.pending_interventions.is_empty();
                let notice = awaiting.then(|| self.t("room.restored_running"));
                self.room_session = Some(RoomSession {
                    room,
                    open: true,
                    bindings,
                    contexts: HashMap::new(),
                    generation_usage: HashMap::new(),
                    job: None,
                    notice,
                    restored: true,
                    approved_transfer: None,
                });
            } else {
                let mut room = Room::new("room-1");
                let owner = self.t("room.owner");
                room.add_participant(Participant::owner("owner", owner))
                    .ok();
                let mut bindings = HashMap::new();
                for (index, binding) in
                    (1..).zip(self.chat_generation_bindings().into_iter().take(8))
                {
                    let id = format!("agent-{index}");
                    room.add_participant(Participant::new(
                        id.clone(),
                        binding.name(),
                        "agent",
                        binding.name(),
                        binding.provider(),
                        false,
                    ))
                    .ok();
                    bindings.insert(id, binding);
                }
                self.room_session = Some(RoomSession {
                    room,
                    open: true,
                    bindings,
                    contexts: HashMap::new(),
                    generation_usage: HashMap::new(),
                    job: None,
                    notice: None,
                    restored: false,
                    approved_transfer: None,
                });
                self.persist_room();
            }
            self.show_room_window = true;
        } else if let Some(session) = &mut self.room_session {
            session.open = true;
            self.show_room_window = true;
        }
    }

    fn room_path(&self) -> PathBuf {
        self.config_dir().join("rooms").join("room-1.json")
    }

    fn load_room(&self) -> Option<Room> {
        let text = std::fs::read_to_string(self.room_path()).ok()?;
        let persisted: PersistedRoom = serde_json::from_str(&text).ok()?;
        (persisted.version == ROOM_VERSION).then_some(persisted.room)
    }

    fn bindings_for(&self, room: &Room) -> HashMap<ParticipantId, GenerationBinding> {
        let current = self.chat_generation_bindings();
        let mut bindings = HashMap::new();
        for participant in &room.participants {
            if participant.kind != ParticipantKind::Agent {
                continue;
            }
            let mut matches = current.iter().filter(|binding| {
                binding.name() == participant.model && binding.provider() == participant.provider
            });
            let Some(binding) = matches.next() else {
                continue;
            };
            if matches.next().is_none() {
                bindings.insert(participant.id.clone(), binding.clone());
            }
        }
        bindings
    }

    fn persist_room(&mut self) {
        let Some(session) = &self.room_session else {
            return;
        };
        let path = self.room_path();
        let result = (|| -> std::io::Result<()> {
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let body = serde_json::to_string(&PersistedRoom {
                version: ROOM_VERSION,
                room: session.room.clone(),
            })
            .map_err(std::io::Error::other)?;
            let temporary = path.with_extension("json.tmp");
            std::fs::write(&temporary, body)?;
            std::fs::rename(temporary, path)
        })();
        if let Some(session) = &mut self.room_session
            && let Err(error) = result
        {
            session.notice = Some(error.to_string());
        }
    }

    pub fn room_restored(&self) -> bool {
        self.room_session
            .as_ref()
            .is_some_and(|session| session.restored)
    }

    /// Explicitly continue a restored running round. Nothing is sent until this is called.
    pub fn room_resume(&mut self) {
        if self.room_restored() {
            if let Some(session) = &mut self.room_session {
                session.restored = false;
                session.notice = None;
            }
            self.dispatch_current_turn();
        }
    }

    pub fn close_room(&mut self) {
        if let Some(session) = &mut self.room_session {
            session.open = false;
        }
        self.show_room_window = false;
    }

    pub fn room(&self) -> Option<&Room> {
        self.room_session.as_ref().map(|session| &session.room)
    }

    pub fn room_mut(&mut self) -> Option<&mut Room> {
        self.room_session.as_mut().map(|session| &mut session.room)
    }

    /// The owner's composer choice, resolved to stable participant IDs before sending.
    pub fn room_send(&mut self, choice: ComposerChoice, text: &str) -> Result<u64, String> {
        let Some(session) = &mut self.room_session else {
            return Err(self.t("room.not_open"));
        };
        let text = text.trim();
        if text.is_empty() {
            return Err(self.t("room.empty_input"));
        }
        let running = session.room.round_running();
        let id = if running {
            session.room.intervene("owner", choice, text)
        } else {
            session.room.ask("owner", choice, text)
        }
        .map_err(|error| self.room_error(error))?;
        if let Some(session) = &mut self.room_session {
            session.restored = false;
        }
        self.persist_room();
        if !running {
            self.dispatch_current_turn();
        }
        Ok(id)
    }

    /// Ask the human owner a question from a named agent, without opening an agent round.
    pub fn room_ask_human(&mut self, author: &str, text: &str) -> Result<u64, String> {
        let text = text.trim();
        if text.is_empty() {
            return Err(self.t("room.empty_input"));
        }
        let Some(session) = &mut self.room_session else {
            return Err(self.t("room.not_open"));
        };
        let id = session
            .room
            .ask_human(author, text)
            .map_err(|error| self.room_error(error))?;
        if let Some(session) = &mut self.room_session {
            session.restored = false;
        }
        self.persist_room();
        Ok(id)
    }

    /// Answer a pending question for the human as the owner, linked to that question.
    pub fn room_answer_human(&mut self, question: u64, text: &str) -> Result<u64, String> {
        let text = text.trim();
        if text.is_empty() {
            return Err(self.t("room.empty_input"));
        }
        let not_open = self.t("room.not_open");
        let no_owner = self.t("room.error.no_owner");
        let Some(session) = &mut self.room_session else {
            return Err(not_open);
        };
        let owner = session
            .room
            .owner()
            .map(|participant| participant.id.clone())
            .ok_or(no_owner)?;
        let id = session
            .room
            .answer_human(&owner, question, text)
            .map_err(|error| self.room_error(error))?;
        if let Some(session) = &mut self.room_session {
            session.restored = false;
        }
        self.persist_room();
        Ok(id)
    }

    /// Questions for the human that still await an owner answer.
    pub fn room_pending_human_questions(&self) -> Vec<&rc_core::chat_room::RoomMessage> {
        self.room()
            .map(|room| room.pending_human_questions())
            .unwrap_or_default()
    }

    /// Start one plain provider turn for the current respondent when it has a configured binding.
    ///
    /// This is deliberately narrow: no tools, no workspace and no second agent is started. Only
    /// the current speaker streams, and only its visible transcript is sent. A manual agent or a
    /// missing/denied provider leaves the question committed and the slot ready to pass; it never
    /// silently sends to another destination.
    fn dispatch_current_turn(&mut self) {
        if let Some(session) = &mut self.room_session {
            session.notice = None;
        }
        let applied = {
            let Some(session) = &mut self.room_session else {
                return;
            };
            if session.job.is_some() {
                return;
            }
            session.room.apply_next_intervention()
        };
        match applied {
            Ok(Some(_)) => self.persist_room(),
            Ok(None) => {}
            Err(error) => {
                let message = self.room_error(error);
                if let Some(session) = &mut self.room_session {
                    session.notice = Some(message);
                }
                return;
            }
        }
        let (participant, binding, view) = {
            let Some(session) = &self.room_session else {
                return;
            };
            if session.job.is_some() {
                return;
            }
            let Some(participant) = session.room.current_speaker().cloned() else {
                return;
            };
            let binding = session.bindings.get(&participant).cloned();
            let Some(info) = session.room.participant(&participant).cloned() else {
                return;
            };
            let system = room_system_prompt(self, &info);
            let view = room_turn_view(&session.room, &info, system);
            (participant, binding, view)
        };
        let approved_transfer = self
            .room_session
            .as_mut()
            .and_then(|session| session.approved_transfer.take())
            .filter(|transfer| transfer.participant == participant);
        self.transfer_turn_fenced = approved_transfer.is_some();
        let Some(binding) = binding else {
            let message = self.tf("room.error.binding", &[("id", &participant)]);
            if let Some(session) = &mut self.room_session {
                session.notice = Some(message);
            }
            return;
        };
        let Some(connection) = connection_for(&binding) else {
            let message = self.tf("room.error.binding", &[("id", &participant)]);
            if let Some(session) = &mut self.room_session {
                session.notice = Some(message);
            }
            return;
        };
        if !connection.looks_local() && !self.settings.agent.allow_remote_models {
            let message = self.t("ai.strata.remote_denied");
            if let Some(session) = &mut self.room_session {
                session.notice = Some(message);
            }
            return;
        }
        let provider = match self.provider_for_connection(&connection) {
            Ok(provider) => provider,
            Err(error) => {
                if let Some(session) = &mut self.room_session {
                    session.notice = Some(error);
                }
                return;
            }
        };
        let compression_profile =
            compression_profile_for(self, provider.as_ref(), &connection, &binding);
        let binding_key = binding_fingerprint(&binding);
        let existing_digest = {
            let Some(session) = &mut self.room_session else {
                return;
            };
            let private_turn = current_room_turn_is_private(&session.room);
            let invalid = session.room.digest(&participant).is_some_and(|digest| {
                !session.room.digest_is_valid(&participant, &binding_key)
                    || digest.entries.iter().any(|entry| {
                        !session
                            .room
                            .messages
                            .iter()
                            .find(|message| message.id == entry.message)
                            .is_some_and(|message| {
                                room_turn_message_allowed(message, &participant, private_turn)
                            })
                    })
            });
            if invalid {
                session.room.remove_digest(&participant);
            }
            session.room.digest(&participant).cloned()
        };
        let digest_header = self.t("room.digest_header");
        let begin_error = {
            let Some(session) = &mut self.room_session else {
                return;
            };
            session.room.begin_speaking(&participant).err()
        };
        if let Some(error) = begin_error {
            let message = self.room_error(error);
            if let Some(session) = &mut self.room_session {
                session.notice = Some(message);
            }
            return;
        }
        self.persist_room();
        let request_model = binding.name().to_string();
        let plan = generation::plan_for_binding(self, binding, GenerationTask::Chat);
        let can_probe = connection.looks_local() || self.settings.agent.allow_remote_models;
        let refusals = generation::ContextRefusalWords::new(self);
        let unknown_context = self.t("room.context_unknown");
        let generation_errors: HashMap<&'static str, String> = [
            "ai.generation.unknown_reasoning",
            "ai.generation.unsupported_reasoning",
            "ai.generation.unknown_runtime",
            "ai.generation.unsupported_runtime",
            "ai.generation.budget_error",
        ]
        .into_iter()
        .map(|key| (key, self.t(key)))
        .collect();
        let control = StreamControl::default();
        let worker_control = control.clone();
        let (sender, receiver) = std::sync::mpsc::channel();
        let technical_compression = self.settings.agent.technical_compression;
        std::thread::spawn(move || {
            if let Some(transfer) = approved_transfer {
                // The owner approved this exact transfer payload. It already fits the target
                // window (full history or reduced with lookup), so no second projection or
                // digest compression runs here.
                let _ = sender.send(RoomEvent::ProviderStarted(Instant::now()));
                let request = ChatRequest::new(request_model.clone(), transfer.messages);
                let mut metrics = rc_llm::GenerationMetrics::default();
                let result = {
                    let mut on_event = |event: StreamEvent<'_>| {
                        let at = Instant::now();
                        match event {
                            StreamEvent::Text(text) => {
                                let _ = sender.send(RoomEvent::Chunk {
                                    text: text.to_string(),
                                    at,
                                });
                            }
                            StreamEvent::Reasoning(text) => {
                                let _ = sender.send(RoomEvent::Reasoning {
                                    characters: text.chars().count(),
                                    at,
                                });
                            }
                            StreamEvent::Metrics(measured) => metrics.merge(measured),
                            _ => {}
                        }
                    };
                    provider
                        .chat_stream_controlled(&request, &worker_control, &mut on_event)
                        .map(|reply| {
                            let _ = sender.send(RoomEvent::ReplyUsage(RoomReplyUsage {
                                at: Instant::now(),
                                input: reply.prompt_tokens,
                                output: reply.answer_tokens,
                                generation: metrics.generation_duration,
                                reasoning: metrics.reasoning_tokens,
                                cached_input: metrics.cached_input_tokens,
                            }));
                            reply.content
                        })
                        .map_err(|error| error.to_string())
                };
                let _ = sender.send(RoomEvent::Done {
                    result,
                    at: Instant::now(),
                });
                return;
            }
            let planned_limit = plan.working_context_limit();
            let requested_output = plan.requested_output();
            let diagnostics = match plan.resolve(
                || {
                    if can_probe {
                        provider.generation_capabilities(&request_model)
                    } else {
                        Ok(Default::default())
                    }
                },
                || {
                    if can_probe {
                        provider.model_context_tokens(&request_model).ok().flatten()
                    } else {
                        None
                    }
                },
                provider.legacy_analysis_hint(),
            ) {
                Ok(diagnostics) => diagnostics,
                Err(error) => {
                    let key = generation::failure_key(&error);
                    let message = generation_errors
                        .get(key)
                        .cloned()
                        .unwrap_or_else(|| error.to_string());
                    let _ = sender.send(RoomEvent::Done {
                        result: Err(message),
                        at: Instant::now(),
                    });
                    return;
                }
            };
            let budget = match (&diagnostics, planned_limit) {
                (Some(diagnostic), _) => diagnostic
                    .resolved
                    .working_context
                    .and_then(|_| diagnostic.projection_budget()),
                (None, Some((window, source))) => Some(
                    generation::ProjectionBudget::new(
                        (window, source),
                        requested_output.unwrap_or(1),
                    )
                    .with_technical(technical_compression),
                ),
                _ => None,
            };
            let Some(budget) = budget else {
                let _ = sender.send(RoomEvent::Done {
                    result: Err(unknown_context),
                    at: Instant::now(),
                });
                return;
            };
            let digest_limit_chars = (budget.window_tokens() / 4).clamp(64, 1024) as usize * 4;
            let project_view = |digest: Option<&RoomDigest>| {
                let (messages, current) = view.messages(digest, &digest_header);
                budget
                    .project(&messages, current)
                    .map(|projection| (projection, messages, current))
            };
            let mut digest = existing_digest;
            let (mut projection, mut messages, mut current) = match project_view(digest.as_ref()) {
                Ok(value) => value,
                Err(error) => {
                    let _ = sender.send(RoomEvent::Done {
                        result: Err(refusals.for_error(&error)),
                        at: Instant::now(),
                    });
                    return;
                }
            };
            let mut technical_report = projection.technical;
            let visible_prior = framed_prompt_tokens(&messages[1..current]);
            let technical_before = projection.share.history < visible_prior;
            let covered = digest
                .as_ref()
                .map(|digest| digest.covered_through)
                .unwrap_or(0);
            let new_messages = view
                .prior
                .iter()
                .filter(|line| line.message > covered)
                .count() as u32;
            let initial_occupancy =
                occupancy_percent(projection.share.occupied(), projection.share.window);
            let trigger =
                evaluate_compression(&compression_profile, initial_occupancy, new_messages);
            let economic = !technical_before
                && matches!(
                    trigger,
                    CompressionTrigger::Occupancy | CompressionTrigger::Cadence
                );
            // Technical fit always runs. Economic compression is optional and never replaces the
            // mandatory fit check; a Disabled profile only skips this second branch.
            if technical_before || economic {
                let next_version = digest
                    .as_ref()
                    .map(|current| current.version + 1)
                    .unwrap_or(1);
                if let Some(candidate) =
                    build_room_digest(&view, &binding_key, next_version, digest_limit_chars)
                {
                    let extends = digest
                        .as_ref()
                        .is_none_or(|current| candidate.covered_through > current.covered_through);
                    if extends
                        && let Ok((mut candidate_projection, candidate_messages, candidate_current)) =
                            project_view(Some(&candidate))
                    {
                        if let Some(existing) = technical_report {
                            let mandatory_after = candidate_projection
                                .share
                                .occupied()
                                .saturating_sub(candidate_projection.share.history);
                            if mandatory_after <= existing.target_tokens
                                && let Ok(adjusted) =
                                    budget.project_to_target(&candidate_messages, candidate_current)
                            {
                                candidate_projection = adjusted;
                            }
                        }
                        let _ = sender.send(RoomEvent::Digest(Box::new(candidate.clone())));
                        digest = Some(candidate);
                        if let Some(report) = candidate_projection.technical {
                            technical_report = Some(report);
                        } else if let Some(mut report) = technical_report {
                            let mandatory_after = candidate_projection
                                .share
                                .occupied()
                                .saturating_sub(candidate_projection.share.history);
                            report.mandatory_tokens = mandatory_after;
                            report.mandatory_exceeds_target =
                                mandatory_after > report.target_tokens;
                            report.after_percent = occupancy_percent(
                                candidate_projection.share.occupied(),
                                candidate_projection.share.window,
                            );
                            technical_report = Some(report);
                        }
                        projection = candidate_projection;
                        messages = candidate_messages;
                        current = candidate_current;
                    }
                }
            }
            let remaining_prior = framed_prompt_tokens(&messages[1..current]);
            let technical = technical_before;
            let compacted = digest.is_some() || projection.share.history < remaining_prior;
            let occupancy = occupancy_percent(projection.share.occupied(), projection.share.window);
            let _ = sender.send(RoomEvent::Context(Box::new(RoomTurnContext {
                share: projection.share,
                compacted,
                digest_version: digest.as_ref().map(|digest| digest.version),
                digest_covered_through: digest.as_ref().map(|digest| digest.covered_through),
                compression: RoomCompression {
                    mode: compression_profile.mode.value,
                    mode_source: compression_profile.mode.source,
                    trigger,
                    occupancy_percent: occupancy,
                    target_percent: compression_profile.target_percent.value,
                    technical,
                },
                technical: technical_report,
            })));
            let request = ChatRequest::new(request_model, projection.messages);
            let request = match &diagnostics {
                Some(diagnostic) => diagnostic.direct(request),
                None => request,
            };
            let _ = sender.send(RoomEvent::ProviderStarted(Instant::now()));
            let mut metrics = rc_llm::GenerationMetrics::default();
            let result = {
                let mut on_event = |event: StreamEvent<'_>| {
                    let at = Instant::now();
                    match event {
                        StreamEvent::Text(text) => {
                            let _ = sender.send(RoomEvent::Chunk {
                                text: text.to_string(),
                                at,
                            });
                        }
                        StreamEvent::Reasoning(text) => {
                            let _ = sender.send(RoomEvent::Reasoning {
                                characters: text.chars().count(),
                                at,
                            });
                        }
                        StreamEvent::Metrics(measured) => metrics.merge(measured),
                        _ => {}
                    }
                };
                provider
                    .chat_stream_controlled(&request, &worker_control, &mut on_event)
                    .map(|reply| {
                        let _ = sender.send(RoomEvent::ReplyUsage(RoomReplyUsage {
                            at: Instant::now(),
                            input: reply.prompt_tokens,
                            output: reply.answer_tokens,
                            generation: metrics.generation_duration,
                            reasoning: metrics.reasoning_tokens,
                            cached_input: metrics.cached_input_tokens,
                        }));
                        reply.content
                    })
                    .map_err(|error| error.to_string())
            };
            let _ = sender.send(RoomEvent::Done {
                result,
                at: Instant::now(),
            });
        });
        if let Some(session) = &mut self.room_session {
            session.job = Some(RoomJob::new(participant, receiver, control));
        }
    }

    /// Drain the active room turn. Returns true when something arrived or finished, so the UI
    /// loop knows to keep redrawing while text streams. It never blocks.
    pub fn poll_room(&mut self) -> bool {
        let mut changed = false;
        let mut received_digest: Option<RoomDigest> = None;
        let mut received_context: Option<(ParticipantId, RoomTurnContext)> = None;
        let mut provider_started_event = false;
        let mut done_at = Instant::now();
        let finished = {
            let Some(session) = &mut self.room_session else {
                return false;
            };
            let Some(job) = &mut session.job else {
                return false;
            };
            loop {
                match job.receiver.try_recv() {
                    Ok(RoomEvent::Digest(digest)) => {
                        received_digest = Some(*digest);
                        changed = true;
                    }
                    Ok(RoomEvent::Context(context)) => {
                        job.prompt_estimate = context
                            .share
                            .instructions
                            .saturating_add(context.share.history)
                            .saturating_add(context.share.active_turn)
                            .saturating_add(context.share.tool_schema);
                        received_context = Some((job.participant.clone(), *context));
                        changed = true;
                    }
                    Ok(RoomEvent::ProviderStarted(at)) => {
                        job.usage.set_transport_phase(job.control.phase().code());
                        job.usage.round_started(at, job.prompt_estimate);
                        provider_started_event = true;
                        changed = true;
                    }
                    Ok(RoomEvent::Chunk { text, at }) => {
                        job.usage.set_transport_phase(job.control.phase().code());
                        job.usage.content(at, text.chars().count(), true);
                        job.partial.push_str(&text);
                        changed = true;
                    }
                    Ok(RoomEvent::Reasoning { characters, at }) => {
                        job.usage.set_transport_phase(job.control.phase().code());
                        job.usage.content(at, characters, false);
                        changed = true;
                    }
                    Ok(RoomEvent::ReplyUsage(usage)) => {
                        job.usage.finish_round(
                            usage.at,
                            usage.input,
                            usage.output,
                            usage.generation,
                            usage.reasoning,
                            usage.cached_input,
                        );
                        changed = true;
                    }
                    Ok(RoomEvent::Done { result, at }) => {
                        done_at = at;
                        break Some((
                            job.participant.clone(),
                            std::mem::take(&mut job.partial),
                            Some(result),
                        ));
                    }
                    Err(TryRecvError::Empty) => break None,
                    Err(TryRecvError::Disconnected) => {
                        done_at = Instant::now();
                        break Some((
                            job.participant.clone(),
                            std::mem::take(&mut job.partial),
                            None,
                        ));
                    }
                }
            }
        };
        if provider_started_event
            && let Err(message) = self.transfer_round_started(chrono::Local::now().timestamp())
        {
            self.report_error(message.clone());
            if let Some(job) = self
                .room_session
                .as_mut()
                .and_then(|session| session.job.as_mut())
            {
                job.control.cancel();
            }
            if let Some(session) = &mut self.room_session {
                session.notice = Some(message);
            }
        }
        let digest_applied = if let Some(digest) = received_digest {
            let owner = self
                .room_session
                .as_ref()
                .and_then(|session| session.job.as_ref())
                .map(|job| job.participant.clone());
            owner.is_some_and(|owner| {
                self.room_session
                    .as_mut()
                    .is_some_and(|session| session.room.set_digest(&owner, digest).is_ok())
            })
        } else {
            false
        };
        if digest_applied {
            self.persist_room();
        }
        if let Some(session) = &mut self.room_session
            && let Some((owner, context)) = received_context
        {
            session.contexts.insert(owner, context);
        }
        let Some((participant, partial, outcome)) = finished else {
            return changed;
        };
        let now = chrono::Local::now().timestamp();
        let had_transfer_turn = self.active_transfer.is_some() || self.transfer_turn_fenced;
        let disconnected = self.t("room.error.disconnected");
        let result = match outcome {
            Some(result) => result,
            None => Err(disconnected),
        };
        if let Some(session) = &mut self.room_session {
            if let Some(job) = &mut session.job {
                if result.is_ok() {
                    job.usage.complete(done_at);
                } else {
                    job.usage.interrupt(done_at);
                }
                let snapshot = job.usage.snapshot(done_at);
                if snapshot.has_activity() {
                    session
                        .generation_usage
                        .insert(participant.clone(), snapshot);
                }
            }
            session.job = None;
        }
        if self.active_transfer.is_some()
            && result.is_ok()
            && let Err(message) = self.transfer_round_started(now)
        {
            // Withhold a late provider reply after the lease was lost. Keep the fence so no
            // automatic continuation/retry can happen; the unresolved record waits for review.
            if let Some(session) = &mut self.room_session {
                session.job = None;
                session.notice = Some(message.clone());
            }
            let _ = self.active_transfer.take();
            self.transfer_turn_fenced = true;
            self.report_error(message);
            return true;
        }
        let (room_error, provider_error) = match result {
            Ok(text) => {
                let text = if text.is_empty() && !partial.is_empty() {
                    partial
                } else {
                    text
                };
                let room_error = self
                    .room_session
                    .as_mut()
                    .and_then(|session| session.room.commit_reply(&participant, text, None).err());
                (room_error, None)
            }
            Err(error) => (None, Some(error)),
        };
        let mut failed = room_error.is_some() || provider_error.is_some();
        let mut message = room_error
            .map(|error| self.room_error(error))
            .or(provider_error);
        if (had_transfer_turn || self.active_transfer.is_some())
            && let Some(error) = self.transfer_turn_finished(!failed, now)
        {
            if message.is_none() {
                message = Some(error.clone());
            }
            self.report_error(error);
            failed = true;
        }
        if let Some(session) = &mut self.room_session {
            session.notice = message;
        }
        if !failed {
            self.persist_room();
            self.dispatch_current_turn();
        }
        true
    }

    /// The text streamed so far by the current speaker, before the final reply is committed.
    pub fn room_partial(&self) -> Option<&str> {
        self.room_session
            .as_ref()
            .and_then(|session| session.job.as_ref())
            .map(|job| job.partial.as_str())
    }

    /// The last projected window use for this participant, after its turn was admitted.
    pub fn room_context(&self, id: &str) -> Option<&RoomTurnContext> {
        self.room_session
            .as_ref()
            .and_then(|session| session.contexts.get(id))
    }

    /// Independent live or last completed generation statistics for one room agent.
    pub fn room_generation_usage(&self, id: &str) -> Option<GenerationStats> {
        let session = self.room_session.as_ref()?;
        if let Some(job) = &session.job
            && job.participant == id
        {
            let snapshot = job.usage.snapshot(Instant::now());
            if snapshot.has_activity() {
                return Some(snapshot);
            }
        }
        session.generation_usage.get(id).copied()
    }

    /// Stop the current stream and keep its partial text, labelled interrupted.
    ///
    /// The worker is cancelled and detached, so a late chunk or completion cannot reach the room.
    /// The interrupted slot is consumed and the round closes without asking any later agent.
    pub fn room_interrupt(&mut self) -> Result<(), String> {
        let not_open = self.t("room.not_open");
        let no_speaker = self.t("room.no_speaker");
        let Some(mut job) = self
            .room_session
            .as_mut()
            .and_then(|session| session.job.take())
        else {
            return Err(if self.room_session.is_some() {
                no_speaker
            } else {
                not_open
            });
        };
        job.control.cancel();
        if self.active_transfer.is_some() {
            let now = chrono::Local::now().timestamp();
            let _ = self.transfer_round_started(now);
            let _ = self.transfer_turn_finished(false, now);
        }
        let participant = job.participant;
        let partial = job.partial;
        let now = Instant::now();
        job.usage.interrupt(now);
        let snapshot = job.usage.snapshot(now);
        let result = {
            let Some(session) = &mut self.room_session else {
                return Err(not_open);
            };
            if snapshot.has_activity() {
                session
                    .generation_usage
                    .insert(participant.clone(), snapshot);
            }
            session.restored = false;
            session.room.interrupt(&participant, partial)
        };
        match result {
            Ok(_) => {
                self.persist_room();
                // A queued public intervention takes the next boundary; with none the room
                // simply stays stopped.
                self.dispatch_current_turn();
                Ok(())
            }
            Err(error) => {
                let message = self.room_error(error);
                if let Some(session) = &mut self.room_session {
                    session.notice = Some(message.clone());
                }
                Err(message)
            }
        }
    }

    pub fn room_job_running(&self) -> bool {
        self.room_session
            .as_ref()
            .and_then(|session| session.job.as_ref())
            .is_some()
    }

    pub fn room_notice(&self) -> Option<&str> {
        self.room_session
            .as_ref()
            .and_then(|session| session.notice.as_deref())
    }

    /// Open a public discussion readiness gate. Every eligible agent must explicitly agree.
    pub fn room_discuss(&mut self, text: &str) -> Result<u64, String> {
        let Some(session) = &mut self.room_session else {
            return Err(self.t("room.not_open"));
        };
        let text = text.trim();
        if text.is_empty() {
            return Err(self.t("room.empty_input"));
        }
        let running = session.room.round_running();
        let id = if running {
            session.room.intervene_discuss("owner", text)
        } else {
            session.room.discuss("owner", text)
        }
        .map_err(|error| self.room_error(error))?;
        if let Some(session) = &mut self.room_session {
            session.restored = false;
        }
        self.persist_room();
        Ok(id)
    }

    /// Record an agent's readiness in the active discussion. A pass is not assent.
    pub fn room_set_ready(&mut self, id: &str, ready: bool) -> Result<bool, String> {
        let Some(session) = &mut self.room_session else {
            return Err(self.t("room.not_open"));
        };
        let all_ready = session
            .room
            .set_ready(id, ready, "")
            .map_err(|error| self.room_error(error))?;
        self.persist_room();
        if all_ready {
            // A completed readiness gate is a turn boundary for any queued intervention.
            self.dispatch_current_turn();
        }
        Ok(all_ready)
    }

    /// Pass the current slot. This is allowed before provider dispatch exists and is never assent.
    pub fn room_pass(&mut self) -> Result<(), String> {
        let Some(session) = &mut self.room_session else {
            return Err(self.t("room.not_open"));
        };
        let Some(speaker) = session.room.current_speaker().cloned() else {
            return Err(self.t("room.no_speaker"));
        };
        session
            .room
            .pass(&speaker)
            .map_err(|error| self.room_error(error))?;
        if let Some(session) = &mut self.room_session {
            session.restored = false;
        }
        self.persist_room();
        self.dispatch_current_turn();
        Ok(())
    }

    /// Add an agent manually. IDs are generated and stable for the open room.
    pub fn room_add_agent(
        &mut self,
        name: &str,
        role: &str,
        model: &str,
        provider: &str,
    ) -> Result<String, String> {
        let name = name.trim();
        if name.is_empty() {
            return Err(self.t("room.name_required"));
        }
        let Some(session) = &mut self.room_session else {
            return Err(self.t("room.not_open"));
        };
        let mut index = session
            .room
            .participants
            .iter()
            .filter(|participant| participant.kind == ParticipantKind::Agent)
            .count()
            + 1;
        let id = loop {
            let id = format!("agent-{index}");
            if session.room.participant(&id).is_none() {
                break id;
            }
            index += 1;
        };
        session
            .room
            .add_participant(Participant::new(
                id.clone(),
                name,
                if role.trim().is_empty() {
                    "agent"
                } else {
                    role
                },
                model,
                provider,
                false,
            ))
            .map_err(|error| self.room_error(error))?;
        self.persist_room();
        Ok(id)
    }

    pub fn room_set_muted(&mut self, id: &str, muted: bool) -> Result<(), String> {
        let Some(session) = &mut self.room_session else {
            return Err(self.t("room.not_open"));
        };
        session
            .room
            .set_muted(id, muted)
            .map_err(|error| self.room_error(error))?;
        self.persist_room();
        Ok(())
    }

    pub fn room_set_paused(&mut self, id: &str, paused: bool) -> Result<(), String> {
        let Some(session) = &mut self.room_session else {
            return Err(self.t("room.not_open"));
        };
        session
            .room
            .set_paused(id, paused)
            .map_err(|error| self.room_error(error))?;
        self.persist_room();
        Ok(())
    }

    /// Messages the owner may read. A private agent-to-agent exchange is not included.
    pub fn room_visible_messages(&self) -> Vec<&rc_core::chat_room::RoomMessage> {
        self.room()
            .map(|room| {
                room.messages
                    .iter()
                    .filter(|message| message.audience.includes("owner"))
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn room_participant(&self, id: &str) -> Option<&Participant> {
        self.room().and_then(|room| room.participant(id))
    }

    pub fn room_current_speaker(&self) -> Option<ParticipantId> {
        self.room().and_then(|room| room.current_speaker().cloned())
    }

    /// A short, localized explanation for a refused room action.
    fn room_error(&self, error: RoomError) -> String {
        match error {
            RoomError::UnknownParticipant(id) => self.tf("room.error.unknown", &[("id", &id)]),
            RoomError::Ineligible(id) => self.tf("room.error.ineligible", &[("id", &id)]),
            RoomError::DuplicateParticipant(id) => self.tf("room.error.duplicate", &[("id", &id)]),
            RoomError::EmptyRoster => self.t("room.error.empty_roster"),
            RoomError::RoundRunning => self.t("room.error.round_running"),
            RoomError::RoundClosed => self.t("room.error.round_closed"),
            RoomError::WrongSlot => self.t("room.error.wrong_slot"),
            RoomError::DuplicateReply => self.t("room.error.duplicate_reply"),
            RoomError::EmptyPrivateAudience => self.t("room.error.private_empty"),
            RoomError::PrivateIntervention => self.t("room.error.private_intervention"),
            RoomError::InvalidDigest => self.t("room.error.invalid_digest"),
            RoomError::NoOwner => self.t("room.error.no_owner"),
            RoomError::NotOwner => self.t("room.error.not_owner"),
            RoomError::UnknownHumanQuestion => self.t("room.error.unknown_human_question"),
        }
    }

    /// The audience as a short label for a transcript line.
    pub fn room_audience_label(&self, audience: &Audience) -> String {
        match audience {
            Audience::Public => self.t("room.audience.public"),
            Audience::Private(readers) => {
                let names: Vec<String> = readers
                    .iter()
                    .map(|id| {
                        self.room_participant(id)
                            .map(|participant| participant.name.clone())
                            .unwrap_or_else(|| id.clone())
                    })
                    .collect();
                self.tf("room.audience.private", &[("names", &names.join(", "))])
            }
        }
    }

    /// The transcript speaker label; a room author is never silently mapped to a single model.
    pub fn room_speaker_label(&self, id: &str) -> String {
        self.room_participant(id)
            .map(|participant| participant.name.clone())
            .unwrap_or_else(|| id.to_string())
    }

    /// A note in the ordinary chat transcript when a room action needs the owner's attention.
    pub fn room_note(&mut self, text: impl Into<String>) {
        self.chat_session.push(Speaker::System, text.into());
    }
}

/// The system prompt for one participant: the shared room rule plus its own instructions.
pub(super) fn room_system_prompt(model: &Model, participant: &Participant) -> String {
    let mut system = model.tf(
        "room.system",
        &[("name", &participant.name), ("role", &participant.role)],
    );
    let instructions = participant.instructions.trim();
    if !instructions.is_empty() {
        system.push_str("\n\n");
        system.push_str(&model.t("room.instructions_prefix"));
        system.push('\n');
        system.push_str(instructions);
    }
    system
}

/// One visible room message kept for this participant's prompt.
#[derive(Clone, Debug)]
struct RoomPromptLine {
    message: u64,
    author: ParticipantId,
    author_name: String,
    self_authored: bool,
    text: String,
}

impl RoomPromptLine {
    fn to_message(&self) -> Message {
        if self.author_name.is_empty() {
            Message::user(self.text.clone())
        } else if self.self_authored {
            Message::assistant(self.text.clone())
        } else {
            Message::user(format!("{}: {}", self.author_name, self.text))
        }
    }
}

/// This participant's own working view of the room before any projection.
#[derive(Clone, Debug)]
struct RoomTurnView {
    system: String,
    prior: Vec<RoomPromptLine>,
    active: Vec<RoomPromptLine>,
}

impl RoomTurnView {
    /// Build the prompt with an optional digest replacing the covered prior prefix.
    fn messages(&self, digest: Option<&RoomDigest>, digest_header: &str) -> (Vec<Message>, usize) {
        let mut messages = vec![Message::system(self.system.clone())];
        let covered_through = digest.map(|digest| digest.covered_through).unwrap_or(0);
        for line in &self.prior {
            if line.message <= covered_through {
                continue;
            }
            messages.push(line.to_message());
        }
        if let Some(digest) = digest {
            messages.push(Message::user(render_room_digest(
                digest,
                digest_header,
                &self.prior,
            )));
        }
        let current = if digest.is_some() {
            messages.len() - 1
        } else {
            messages.len()
        };
        for line in &self.active {
            messages.push(line.to_message());
        }
        (messages, current)
    }
}

fn room_line(room: &Room, message: &RoomMessage, self_id: &str) -> RoomPromptLine {
    let author_name = room
        .participant(&message.author)
        .map(|participant| participant.name.clone())
        .unwrap_or_else(|| message.author.clone());
    RoomPromptLine {
        message: message.id,
        author: message.author.clone(),
        author_name,
        self_authored: message.author == self_id,
        text: message.text.clone(),
    }
}

/// A public turn may only use public history; a private turn may use the public history plus
/// private messages this participant may read. Private exchanges of other participants stay
/// isolated in both cases.
fn room_turn_message_allowed(message: &RoomMessage, participant: &str, private_turn: bool) -> bool {
    if !message.audience.includes(participant) {
        return false;
    }
    matches!(message.audience, Audience::Public) || private_turn
}

fn current_room_turn_is_private(room: &Room) -> bool {
    room.round
        .as_ref()
        .and_then(|round| {
            room.messages
                .iter()
                .find(|message| message.id == round.question)
        })
        .is_some_and(|message| matches!(message.audience, Audience::Private(_)))
}

/// Build this participant's own working view from the shared transcript.
///
/// Only messages this participant may read and that belong to the current turn's privacy
/// scope are considered. A public turn excludes every private message (even one addressed to
/// this participant), while a private turn may include its authorized private history. The
/// current round's question and replies form the active turn; earlier allowed messages are
/// eligible history. A queued intervention that has not opened its round yet stays out of both.
fn room_turn_view(room: &Room, participant: &Participant, system: String) -> RoomTurnView {
    let private_turn = current_room_turn_is_private(room);
    let visible: Vec<&RoomMessage> = room
        .messages
        .iter()
        .filter(|message| room_turn_message_allowed(message, &participant.id, private_turn))
        .collect();
    let question = room.round.as_ref().map(|round| (round.id, round.question));
    if let Some((round_id, question_id)) = question
        && let Some(position) = visible.iter().position(|message| message.id == question_id)
    {
        let prior = visible[..position]
            .iter()
            .map(|message| room_line(room, message, &participant.id))
            .collect();
        let active = visible[position..]
            .iter()
            .filter(|message| message.id == question_id || message.round == Some(round_id))
            .map(|message| room_line(room, message, &participant.id))
            .collect();
        return RoomTurnView {
            system,
            prior,
            active,
        };
    }
    let transcript = visible
        .iter()
        .map(|message| {
            let author = room
                .participant(&message.author)
                .map(|participant| participant.name.as_str())
                .unwrap_or(message.author.as_str());
            format!("{author}: {}", message.text)
        })
        .collect::<Vec<_>>()
        .join("\n");
    RoomTurnView {
        system,
        prior: Vec::new(),
        active: vec![RoomPromptLine {
            message: 0,
            author: String::new(),
            author_name: String::new(),
            self_authored: false,
            text: transcript,
        }],
    }
}

/// Render the participant's digest as data in a user message, with source references.
fn render_room_digest(
    digest: &RoomDigest,
    header_template: &str,
    prior: &[RoomPromptLine],
) -> String {
    let header = header_template
        .replace("{version}", &digest.version.to_string())
        .replace("{through}", &digest.covered_through.to_string());
    let mut out = header;
    for entry in &digest.entries {
        let author = prior
            .iter()
            .find(|line| line.message == entry.message)
            .map(|line| line.author_name.as_str())
            .unwrap_or(entry.author.as_str());
        out.push_str(&format!("\n[#{} {}] {}", entry.message, author, entry.text));
    }
    out
}

/// Opaque stable fingerprint of one provider binding; no URL or secret is stored.
fn binding_fingerprint(binding: &GenerationBinding) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for part in [
        binding.provider(),
        binding.endpoint(),
        binding.name(),
        binding.connection().unwrap_or(""),
    ] {
        for byte in part.as_bytes() {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
        hash ^= 0xff;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}")
}

const DIGEST_KEEP_TAIL: usize = 4;
const DIGEST_ENTRY_CHARS: usize = 120;

fn sentence_score(sentence: &str) -> u32 {
    let lower = sentence.to_lowercase();
    let mut score = 0;
    if sentence.chars().any(|character| character.is_ascii_digit()) {
        score += 2;
    }
    if sentence.contains('?') {
        score += 2;
    }
    for cue in [
        "must",
        "need",
        "never",
        "cannot",
        "can't",
        "should",
        "not ",
        "decid",
        "agree",
        "disagree",
        "object",
        "constraint",
        "unresolved",
        "commit",
        "plan",
        "why",
        "how",
        "todo",
    ] {
        if lower.contains(cue) {
            score += 2;
        }
    }
    score
}

fn split_sentences(text: &str) -> Vec<String> {
    let mut sentences = Vec::new();
    let mut current = String::new();
    for character in text.chars() {
        current.push(character);
        if matches!(character, '.' | '!' | '?' | ';') {
            let trimmed = current.trim();
            if !trimmed.is_empty() {
                sentences.push(trimmed.to_string());
            }
            current.clear();
        }
    }
    let trimmed = current.trim();
    if !trimmed.is_empty() {
        sentences.push(trimmed.to_string());
    }
    sentences
}

/// Deterministic extract of one message: first sentence plus the most informative sentences
/// (numbers, questions, constraints, decisions), preserving their original order.
fn digest_excerpt(text: &str, max_chars: usize) -> String {
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() || max_chars == 0 {
        return String::new();
    }
    if collapsed.chars().count() <= max_chars {
        return collapsed;
    }
    let sentences = split_sentences(&collapsed);
    if sentences.len() <= 1 {
        let mut out: String = collapsed
            .chars()
            .take(max_chars.saturating_sub(1))
            .collect();
        out.push('…');
        return out;
    }
    let mut chosen = vec![false; sentences.len()];
    chosen[0] = true;
    let mut used = sentences[0].chars().count() + 1;
    let mut order: Vec<usize> = (1..sentences.len()).collect();
    order.sort_by_key(|&index| std::cmp::Reverse((sentence_score(&sentences[index]), index)));
    for index in order {
        let cost = sentences[index].chars().count() + 1;
        if used + cost <= max_chars {
            chosen[index] = true;
            used += cost;
        }
    }
    let selected: Vec<&str> = sentences
        .iter()
        .enumerate()
        .filter(|(index, _)| chosen[*index])
        .map(|(_, sentence)| sentence.as_str())
        .collect();
    let mut out = selected.join(" ");
    if out.chars().count() > max_chars {
        out = out.chars().take(max_chars.saturating_sub(1)).collect();
    }
    if chosen.iter().any(|selected| !selected) {
        if out.chars().count() >= max_chars {
            out = out.chars().take(max_chars.saturating_sub(1)).collect();
        }
        out.push('…');
    }
    out
}

/// Rebuild a participant's digest from original visible messages, covering the oldest prefix
/// that fits the character budget and leaving the recent tail verbatim.
fn build_room_digest(
    view: &RoomTurnView,
    binding: &str,
    version: u64,
    limit_chars: usize,
) -> Option<RoomDigest> {
    if view.prior.len() <= DIGEST_KEEP_TAIL || limit_chars < 32 {
        return None;
    }
    let candidates = &view.prior[..view.prior.len() - DIGEST_KEEP_TAIL];
    let mut remaining = limit_chars;
    let mut entries = Vec::new();
    let mut covered_through = 0;
    for line in candidates {
        if line.message == 0 {
            continue;
        }
        let overhead = line.author_name.chars().count() + line.message.to_string().len() + 6;
        let room_for_text = remaining.saturating_sub(overhead);
        if room_for_text < 24 {
            break;
        }
        let excerpt = digest_excerpt(&line.text, room_for_text.min(DIGEST_ENTRY_CHARS));
        if excerpt.is_empty() {
            continue;
        }
        let cost = excerpt.chars().count() + overhead;
        if cost > remaining {
            break;
        }
        remaining -= cost;
        covered_through = line.message;
        entries.push(DigestEntry {
            message: line.message,
            author: line.author.clone(),
            text: excerpt,
        });
    }
    if entries.is_empty() {
        return None;
    }
    Some(RoomDigest {
        version,
        binding: binding.to_string(),
        covered_through,
        entries,
    })
}

/// Map the binding's provider label to a connection the existing transport understands.
fn connection_for(binding: &GenerationBinding) -> Option<ProviderConnection> {
    let kind = match binding.provider() {
        "ollama" => ProviderKind::Ollama,
        "strata" => ProviderKind::Strata,
        "deepseek" => ProviderKind::DeepSeek,
        "ollama-cloud" => ProviderKind::OllamaCloud,
        "localmaxxer" => ProviderKind::LocalMaxxer,
        _ => return None,
    };
    let mut connection = ProviderConnection::new(
        binding.connection().unwrap_or("room"),
        binding.endpoint().to_string(),
    );
    connection.kind = kind;
    Some(connection)
}

/// Resolve the effective service from the connection kind and established locality evidence.
///
/// A loopback URL alone is not proof of local weights; an Ollama model behind a local bridge is
/// still Ollama Cloud, and unclassified Strata stays Other rather than claiming local inference.
fn service_class(
    connection: &ProviderConnection,
    provider: &dyn Provider,
    model: &str,
) -> ServiceClass {
    let local_weights = || {
        connection.looks_local()
            && provider
                .model_details(model)
                .ok()
                .flatten()
                .is_some_and(|details| details.local_weights)
    };
    match connection.kind {
        ProviderKind::DeepSeek => ServiceClass::DeepSeek,
        ProviderKind::OllamaCloud => ServiceClass::OllamaCloud,
        ProviderKind::Ollama => {
            if local_weights() {
                ServiceClass::OllamaLocal
            } else {
                ServiceClass::OllamaCloud
            }
        }
        ProviderKind::Strata => {
            if local_weights() {
                ServiceClass::StrataLocal
            } else {
                ServiceClass::Other
            }
        }
        ProviderKind::LlamaCpp => {
            if local_weights() {
                ServiceClass::LlamaCppLocal
            } else {
                ServiceClass::Other
            }
        }
        ProviderKind::LocalMaxxer => {
            if local_weights() {
                // Local engine compression behaviour matches the other local engine class.
                ServiceClass::StrataLocal
            } else {
                ServiceClass::Other
            }
        }
        // A generic OpenAI-compatible endpoint has no engine identity of its own; even with
        // local weights it is classified as an unclassified service, never as a named engine.
        ProviderKind::OpenAiCompatible => ServiceClass::Other,
    }
}

fn compression_profile_for(
    model: &Model,
    provider: &dyn Provider,
    connection: &ProviderConnection,
    binding: &GenerationBinding,
) -> ResolvedProfile {
    let service = service_class(connection, provider, binding.name());
    let connection_key = binding.connection().unwrap_or(binding.endpoint());
    model
        .settings
        .agent
        .compression
        .resolve(service, connection_key)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rc_core::chat_room::Audience;
    use rc_core::config::Settings;
    use rc_core::generation::GenerationBinding;
    use rc_core::location::Location;
    use rc_llm::{ChatReply, LlmError, Model as LlmModel, Provider};
    use std::sync::Arc;

    fn room_capabilities() -> rc_core::generation::GenerationCapabilities {
        rc_core::generation::GenerationCapabilities {
            effective_context: Some(rc_core::generation::ContextCapacity {
                tokens: std::num::NonZeroU64::new(8_192).unwrap(),
                source: rc_core::generation::ContextSource::ProviderReported,
            }),
            ..Default::default()
        }
    }

    #[derive(Debug)]
    struct Echo;

    impl Provider for Echo {
        fn kind(&self) -> &'static str {
            "ollama"
        }

        fn base_url(&self) -> &str {
            "http://127.0.0.1:11434"
        }

        fn list_models(&self) -> Result<Vec<LlmModel>, LlmError> {
            Ok(Vec::new())
        }

        fn generation_capabilities(
            &self,
            _model: &str,
        ) -> Result<rc_core::generation::GenerationCapabilities, LlmError> {
            Ok(room_capabilities())
        }

        fn chat(&self, request: &rc_llm::ChatRequest) -> Result<ChatReply, LlmError> {
            Ok(ChatReply {
                content: "room answer".into(),
                model: request.model.clone(),
                done_reason: Some("stop".into()),
                prompt_tokens: None,
                answer_tokens: None,
                tool_calls: Vec::new(),
                reasoning: None,
            })
        }
    }

    fn model(dir: &std::path::Path) -> Model {
        let mut model = Model::for_test(
            Settings::default(),
            Location::local(dir),
            Location::local(dir),
        );
        model.config_dir_override = Some(dir.to_path_buf());
        model
    }

    #[test]
    fn the_room_roster_and_composer_resolve_stable_ids() {
        let dir = tempfile::tempdir().unwrap();
        let mut model = model(dir.path());
        model.open_room();
        let a = model
            .room_add_agent("Anchor", "reviewer", "deepseek:8b", "Ollama")
            .unwrap();
        let b = model
            .room_add_agent("Bridge", "challenger", "deepseek:8b", "DeepSeek API")
            .unwrap();
        assert_ne!(a, b);

        model
            .room_send(ComposerChoice::PublicTo(b.clone()), "check this")
            .unwrap();
        assert_eq!(model.room_current_speaker().as_deref(), Some(b.as_str()));
        let question = model.room().unwrap().messages.last().unwrap();
        assert_eq!(question.audience, Audience::Public);
        assert_eq!(question.respondent.as_deref(), Some(b.as_str()));
        assert_eq!(model.room_speaker_label(&b), "Bridge");

        model.room_pass().unwrap();
        assert!(model.room_current_speaker().is_none());
    }

    #[test]
    fn the_room_roster_and_transcript_survive_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let mut first = model(dir.path());
        first.open_room();
        first
            .room_add_agent("Anchor", "reviewer", "m1", "Ollama")
            .unwrap();
        first
            .room_add_agent("Bridge", "challenger", "m2", "API")
            .unwrap();
        first
            .room_send(ComposerChoice::PublicTo("agent-1".into()), "persist me")
            .unwrap();
        drop(first);

        let mut second = model(dir.path());
        second.open_room();
        let room = second.room().unwrap();
        assert_eq!(room.participants.len(), 3, "owner and two agents");
        assert_eq!(room.participants[1].name, "Anchor");
        assert_eq!(room.messages.len(), 1);
        assert_eq!(room.messages[0].text, "persist me");
        assert!(second.room_restored());
        assert!(
            second.room_session.as_ref().unwrap().bindings.is_empty(),
            "no provider authority is restored from disk"
        );
        let saved = std::fs::read_to_string(dir.path().join("rooms").join("room-1.json")).unwrap();
        assert!(!saved.contains("bindings"));
        assert!(!saved.contains("api_key"));
        assert!(!saved.contains("http://"));
    }

    #[test]
    fn a_restored_round_sends_nothing_until_resumed() {
        let dir = tempfile::tempdir().unwrap();
        let mut first = model(dir.path());
        first.set_ai_provider(Some(Arc::new(Echo)));
        first.open_room();
        let a = first
            .room_add_agent("Anchor", "reviewer", "m1", "Ollama")
            .unwrap();
        first.room_session.as_mut().unwrap().bindings.insert(
            a.clone(),
            GenerationBinding::new(None, "ollama", "http://127.0.0.1:11434", "m1").unwrap(),
        );
        first
            .room_send(ComposerChoice::PublicTo(a), "resume me")
            .unwrap();
        drop(first);

        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let mut second = model(dir.path());
        second.set_ai_provider(Some(Arc::new(Capture(seen.clone()))));
        second.open_room();
        second.room_session.as_mut().unwrap().bindings.insert(
            "agent-1".into(),
            GenerationBinding::new(None, "ollama", "http://127.0.0.1:11434", "m1").unwrap(),
        );
        assert!(second.room_restored());
        assert!(!second.room_job_running());
        assert!(
            seen.lock().unwrap().is_empty(),
            "nothing was sent on restore"
        );
        second.room_resume();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while second.room_job_running() {
            assert!(std::time::Instant::now() < deadline);
            second.poll_room();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(seen.lock().unwrap().join("\n").contains("resume me"));
    }

    #[test]
    fn a_private_room_message_is_not_visible_to_the_owner_unless_listed() {
        let dir = tempfile::tempdir().unwrap();
        let mut model = model(dir.path());
        model.open_room();
        let a = model
            .room_add_agent("Anchor", "reviewer", "m1", "Ollama")
            .unwrap();
        let b = model
            .room_add_agent("Bridge", "challenger", "m2", "API")
            .unwrap();
        model
            .room_send(ComposerChoice::Private(b.clone()), "aside")
            .unwrap();
        let visible = model.room_visible_messages();
        assert_eq!(visible.len(), 1, "the owner asked the private question");
        assert!(visible[0].audience.includes("owner"));
        assert!(!visible[0].audience.includes(&a));
    }

    #[derive(Debug)]
    struct Capture(Arc<std::sync::Mutex<Vec<String>>>);

    impl Provider for Capture {
        fn kind(&self) -> &'static str {
            "ollama"
        }

        fn base_url(&self) -> &str {
            "http://127.0.0.1:11434"
        }

        fn list_models(&self) -> Result<Vec<LlmModel>, LlmError> {
            Ok(Vec::new())
        }

        fn generation_capabilities(
            &self,
            _model: &str,
        ) -> Result<rc_core::generation::GenerationCapabilities, LlmError> {
            Ok(room_capabilities())
        }

        fn chat(&self, request: &rc_llm::ChatRequest) -> Result<ChatReply, LlmError> {
            self.0.lock().unwrap().extend(
                request
                    .messages
                    .iter()
                    .map(|message| message.content.clone()),
            );
            Ok(ChatReply {
                content: "seen".into(),
                model: request.model.clone(),
                done_reason: Some("stop".into()),
                prompt_tokens: None,
                answer_tokens: None,
                tool_calls: Vec::new(),
                reasoning: None,
            })
        }
    }

    #[test]
    fn a_provider_turn_does_not_see_another_agents_private_message() {
        let dir = tempfile::tempdir().unwrap();
        let mut model = model(dir.path());
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        model.set_ai_provider(Some(Arc::new(Capture(seen.clone()))));
        model.open_room();
        let a = model
            .room_add_agent("Anchor", "reviewer", "m1", "Ollama")
            .unwrap();
        let b = model
            .room_add_agent("Bridge", "challenger", "m1", "Ollama")
            .unwrap();
        model.room_session.as_mut().unwrap().bindings.insert(
            a.clone(),
            GenerationBinding::new(None, "ollama", "http://127.0.0.1:11434", "m1").unwrap(),
        );
        model
            .room_send(ComposerChoice::Private(b), "secret aside")
            .unwrap();
        model.room_pass().unwrap();
        model
            .room_send(ComposerChoice::PublicTo(a), "public question")
            .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while model.room_job_running() {
            assert!(std::time::Instant::now() < deadline);
            model.poll_room();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let texts = seen.lock().unwrap().join("\n");
        assert!(texts.contains("public question"));
        assert!(!texts.contains("secret aside"));
    }

    #[test]
    fn a_public_turn_never_inherits_the_same_agents_private_aside_or_stale_digest() {
        let dir = tempfile::tempdir().unwrap();
        let mut model = model(dir.path());
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        model.set_ai_provider(Some(Arc::new(Capture(seen.clone()))));
        model.open_room();
        let a = model
            .room_add_agent("Anchor", "reviewer", "m1", "Ollama")
            .unwrap();
        let binding =
            GenerationBinding::new(None, "ollama", "http://127.0.0.1:11434", "m1").unwrap();
        model
            .room_session
            .as_mut()
            .unwrap()
            .bindings
            .insert(a.clone(), binding.clone());
        model
            .room_send(ComposerChoice::Private(a.clone()), "SOUKROMÉ PRO A")
            .unwrap();
        let settle = |model: &mut Model| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while model.room_job_running() || model.room_current_speaker().is_some() {
                assert!(std::time::Instant::now() < deadline);
                model.poll_room();
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        };
        settle(&mut model);
        if model.room_current_speaker().is_some() {
            model.room_pass().unwrap();
        }
        // A previously built digest names the private message for this same agent.
        let (private_id, private_author) = {
            let room = model.room().unwrap();
            let message = room
                .messages
                .iter()
                .find(|message| message.text == "SOUKROMÉ PRO A")
                .unwrap();
            (message.id, message.author.clone())
        };
        model
            .room_session
            .as_mut()
            .unwrap()
            .room
            .set_digest(
                &a,
                RoomDigest {
                    version: 1,
                    binding: binding_fingerprint(&binding),
                    covered_through: private_id,
                    entries: vec![DigestEntry {
                        message: private_id,
                        author: private_author,
                        text: "SOUKROMÉ PRO A".into(),
                    }],
                },
            )
            .unwrap();
        seen.lock().unwrap().clear();
        model
            .room_send(ComposerChoice::PublicTo(a.clone()), "VEŘEJNÁ OTÁZKA")
            .unwrap();
        settle(&mut model);
        let texts = seen.lock().unwrap().join("\n");
        assert!(texts.contains("VEŘEJNÁ OTÁZKA"));
        assert!(
            !texts.contains("SOUKROMÉ PRO A"),
            "a public turn must not use the same agent's private aside or old digest"
        );
        let room = model.room().unwrap();
        assert!(
            room.digest(&a)
                .is_none_or(|digest| digest.entries.iter().all(|entry| {
                    room.messages
                        .iter()
                        .find(|message| message.id == entry.message)
                        .is_some_and(|message| matches!(message.audience, Audience::Public))
                }))
        );
    }

    #[test]
    fn a_named_agent_turn_is_dispatched_and_committed_once() {
        let dir = tempfile::tempdir().unwrap();
        let mut model = model(dir.path());
        model.set_ai_provider(Some(Arc::new(Echo)));
        model.open_room();
        let a = model
            .room_add_agent("Anchor", "reviewer", "m1", "Ollama")
            .unwrap();
        model.room_session.as_mut().unwrap().bindings.insert(
            a.clone(),
            GenerationBinding::new(None, "ollama", "http://127.0.0.1:11434", "m1").unwrap(),
        );
        model
            .room_send(ComposerChoice::PublicTo(a.clone()), "ask the room")
            .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while model.room_current_speaker().is_some() {
            assert!(
                std::time::Instant::now() < deadline,
                "the room turn settles"
            );
            model.poll_room();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let replies: Vec<_> = model
            .room()
            .unwrap()
            .messages
            .iter()
            .filter(|message| message.author == a && message.reply_to.is_some())
            .collect();
        assert_eq!(replies.len(), 1);
        assert_eq!(replies[0].text, "room answer");
    }

    #[test]
    fn ask_everyone_answers_each_bound_agent_in_roster_order_once() {
        let dir = tempfile::tempdir().unwrap();
        let mut model = model(dir.path());
        model.set_ai_provider(Some(Arc::new(Echo)));
        model.open_room();
        let a = model
            .room_add_agent("Anchor", "reviewer", "m1", "Ollama")
            .unwrap();
        let b = model
            .room_add_agent("Bridge", "challenger", "m1", "Ollama")
            .unwrap();
        for id in [&a, &b] {
            model.room_session.as_mut().unwrap().bindings.insert(
                id.clone(),
                GenerationBinding::new(None, "ollama", "http://127.0.0.1:11434", "m1").unwrap(),
            );
        }
        model
            .room_send(ComposerChoice::AskEveryone, "everyone?")
            .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while model.room_current_speaker().is_some() || model.room_job_running() {
            assert!(std::time::Instant::now() < deadline);
            model.poll_room();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let replies: Vec<_> = model
            .room()
            .unwrap()
            .messages
            .iter()
            .filter(|message| message.reply_to.is_some())
            .map(|message| message.author.clone())
            .collect();
        assert_eq!(replies, [a, b]);
        assert_eq!(
            model.room().unwrap().round.as_ref().unwrap().state,
            rc_core::chat_room::RoundState::Complete
        );
    }

    #[test]
    fn a_remote_room_turn_waits_for_the_remote_models_setting() {
        let dir = tempfile::tempdir().unwrap();
        let mut model = model(dir.path());
        model.set_ai_provider(Some(Arc::new(Echo)));
        model.settings.agent.allow_remote_models = false;
        model.open_room();
        let a = model
            .room_add_agent("Remote", "reviewer", "m1", "DeepSeek API")
            .unwrap();
        model.room_session.as_mut().unwrap().bindings.insert(
            a.clone(),
            GenerationBinding::new(None, "deepseek", "https://api.deepseek.com", "m1").unwrap(),
        );
        model
            .room_send(ComposerChoice::PublicTo(a), "ask remotely")
            .unwrap();
        assert!(!model.room_job_running());
        assert!(model.room_notice().is_some());
        assert!(model.room_current_speaker().is_some());
    }

    #[test]
    fn a_discussion_is_ready_only_when_every_agent_agrees() {
        let dir = tempfile::tempdir().unwrap();
        let mut model = model(dir.path());
        model.open_room();
        let a = model
            .room_add_agent("Anchor", "reviewer", "m1", "Ollama")
            .unwrap();
        let b = model
            .room_add_agent("Bridge", "challenger", "m2", "API")
            .unwrap();
        model.room_discuss("start?").unwrap();
        assert!(!model.room_set_ready(&a, true).unwrap());
        assert!(model.room_set_ready(&b, true).unwrap());
        assert_eq!(
            model.room().unwrap().round.as_ref().unwrap().state,
            rc_core::chat_room::RoundState::Complete
        );
    }

    #[test]
    fn an_empty_composer_text_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let mut model = model(dir.path());
        model.open_room();
        let a = model
            .room_add_agent("Anchor", "reviewer", "m1", "Ollama")
            .unwrap();
        assert!(model.room_send(ComposerChoice::PublicTo(a), "   ").is_err());
    }

    #[derive(Debug)]
    struct GatedStream {
        chunks: Vec<String>,
        release: Arc<std::sync::atomic::AtomicBool>,
        cancelled: Arc<std::sync::atomic::AtomicBool>,
    }

    impl Provider for GatedStream {
        fn kind(&self) -> &'static str {
            "ollama"
        }

        fn base_url(&self) -> &str {
            "http://127.0.0.1:11434"
        }

        fn list_models(&self) -> Result<Vec<LlmModel>, LlmError> {
            Ok(Vec::new())
        }

        fn generation_capabilities(
            &self,
            _model: &str,
        ) -> Result<rc_core::generation::GenerationCapabilities, LlmError> {
            Ok(room_capabilities())
        }

        fn chat(&self, _request: &rc_llm::ChatRequest) -> Result<ChatReply, LlmError> {
            unreachable!("the room uses the streaming path")
        }

        fn chat_stream_controlled(
            &self,
            request: &rc_llm::ChatRequest,
            control: &rc_llm::StreamControl,
            on_event: &mut dyn FnMut(rc_llm::StreamEvent<'_>),
        ) -> Result<ChatReply, LlmError> {
            use std::sync::atomic::Ordering;
            for chunk in &self.chunks {
                on_event(rc_llm::StreamEvent::Text(chunk));
            }
            while !self.release.load(Ordering::Acquire) {
                if control.is_cancelled() {
                    self.cancelled.store(true, Ordering::Release);
                    return Err(LlmError::new("request cancelled"));
                }
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
            Ok(ChatReply {
                content: self.chunks.concat(),
                model: request.model.clone(),
                done_reason: Some("stop".into()),
                prompt_tokens: None,
                answer_tokens: None,
                tool_calls: Vec::new(),
                reasoning: None,
            })
        }
    }

    fn wait_for_partial(model: &mut Model, expected: &str) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while model.room_partial() != Some(expected) {
            assert!(
                std::time::Instant::now() < deadline,
                "the streamed text arrives"
            );
            model.poll_room();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    #[test]
    fn the_current_speaker_streams_live_and_commits_one_final_reply() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let dir = tempfile::tempdir().unwrap();
        let release = Arc::new(AtomicBool::new(false));
        let mut model = model(dir.path());
        model.set_ai_provider(Some(Arc::new(GatedStream {
            chunks: vec!["Hel".into(), "lo".into()],
            release: release.clone(),
            cancelled: Arc::new(AtomicBool::new(false)),
        })));
        model.open_room();
        let a = model
            .room_add_agent("Anchor", "reviewer", "m1", "Ollama")
            .unwrap();
        model.room_session.as_mut().unwrap().bindings.insert(
            a.clone(),
            GenerationBinding::new(None, "ollama", "http://127.0.0.1:11434", "m1").unwrap(),
        );
        model
            .room_send(ComposerChoice::PublicTo(a.clone()), "stream please")
            .unwrap();
        wait_for_partial(&mut model, "Hello");
        let before: Vec<_> = model
            .room()
            .unwrap()
            .messages
            .iter()
            .filter(|message| message.reply_to.is_some())
            .collect();
        assert!(before.is_empty(), "nothing is committed while streaming");

        release.store(true, Ordering::Release);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while model.room_job_running() {
            assert!(std::time::Instant::now() < deadline);
            model.poll_room();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let replies: Vec<_> = model
            .room()
            .unwrap()
            .messages
            .iter()
            .filter(|message| message.author == a && message.reply_to.is_some())
            .collect();
        assert_eq!(replies.len(), 1);
        assert_eq!(replies[0].text, "Hello");
        assert!(!replies[0].interrupted);
        assert_eq!(model.room_partial(), None);
    }

    #[test]
    fn interrupting_a_stream_keeps_the_partial_labelled_and_stops_the_round() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let dir = tempfile::tempdir().unwrap();
        let release = Arc::new(AtomicBool::new(false));
        let cancelled = Arc::new(AtomicBool::new(false));
        let mut model = model(dir.path());
        model.set_ai_provider(Some(Arc::new(GatedStream {
            chunks: vec!["Half ".into()],
            release: release.clone(),
            cancelled: cancelled.clone(),
        })));
        model.open_room();
        let a = model
            .room_add_agent("Anchor", "reviewer", "m1", "Ollama")
            .unwrap();
        let b = model
            .room_add_agent("Bridge", "challenger", "m1", "Ollama")
            .unwrap();
        for id in [&a, &b] {
            model.room_session.as_mut().unwrap().bindings.insert(
                id.clone(),
                GenerationBinding::new(None, "ollama", "http://127.0.0.1:11434", "m1").unwrap(),
            );
        }
        model.room_send(ComposerChoice::AskEveryone, "go").unwrap();
        wait_for_partial(&mut model, "Half ");
        model.room_interrupt().unwrap();
        assert!(!model.room_job_running());
        assert_eq!(model.room_partial(), None);
        assert!(model.room_current_speaker().is_none());

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !cancelled.load(Ordering::Acquire) {
            assert!(
                std::time::Instant::now() < deadline,
                "the worker observes cancellation"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let round = model.room().unwrap().round.as_ref().unwrap();
        assert_eq!(round.state, rc_core::chat_room::RoundState::Complete);
        assert_eq!(
            round.slots[0].state,
            rc_core::chat_room::SlotState::Interrupted
        );
        let replies: Vec<_> = model
            .room()
            .unwrap()
            .messages
            .iter()
            .filter(|message| message.reply_to.is_some())
            .collect();
        assert_eq!(replies.len(), 1, "the second agent is never asked");
        assert_eq!(replies[0].author, a);
        assert_eq!(replies[0].text, "Half ");
        assert!(replies[0].interrupted);

        release.store(true, Ordering::Release);
        std::thread::sleep(std::time::Duration::from_millis(30));
        assert!(!model.poll_room());
        assert_eq!(
            model
                .room()
                .unwrap()
                .messages
                .iter()
                .filter(|message| message.reply_to.is_some())
                .count(),
            1,
            "a late completion cannot commit a second reply"
        );
        let saved = std::fs::read_to_string(dir.path().join("rooms").join("room-1.json")).unwrap();
        assert!(saved.contains("\"interrupted\":true"));
    }

    #[test]
    fn a_public_intervention_queued_during_streaming_takes_the_next_boundary() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let dir = tempfile::tempdir().unwrap();
        let release = Arc::new(AtomicBool::new(false));
        let mut model = model(dir.path());
        model.set_ai_provider(Some(Arc::new(GatedStream {
            chunks: vec!["part".into()],
            release: release.clone(),
            cancelled: Arc::new(AtomicBool::new(false)),
        })));
        model.open_room();
        let a = model
            .room_add_agent("Anchor", "reviewer", "m1", "Ollama")
            .unwrap();
        let b = model
            .room_add_agent("Bridge", "challenger", "m1", "Ollama")
            .unwrap();
        for id in [&a, &b] {
            model.room_session.as_mut().unwrap().bindings.insert(
                id.clone(),
                GenerationBinding::new(None, "ollama", "http://127.0.0.1:11434", "m1").unwrap(),
            );
        }
        model
            .room_send(ComposerChoice::PublicTo(a.clone()), "first")
            .unwrap();
        wait_for_partial(&mut model, "part");
        let redirect = model
            .room_send(ComposerChoice::PublicTo(b.clone()), "redirect now")
            .unwrap();
        let message = model
            .room()
            .unwrap()
            .messages
            .iter()
            .find(|message| message.id == redirect)
            .unwrap();
        assert_eq!(message.text, "redirect now");
        assert_eq!(message.respondent.as_deref(), Some(b.as_str()));
        assert_eq!(message.round, None, "recorded before its round opens");
        assert_eq!(model.room().unwrap().pending_interventions.len(), 1);
        assert_eq!(model.room_current_speaker().as_deref(), Some(a.as_str()));
        assert!(model.room_job_running(), "the current turn keeps streaming");
        let saved = std::fs::read_to_string(dir.path().join("rooms").join("room-1.json")).unwrap();
        assert!(saved.contains("\"pending_interventions\""));
        assert!(saved.contains("redirect now"));

        release.store(true, Ordering::Release);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while model.room_job_running() || model.room_current_speaker().is_some() {
            assert!(std::time::Instant::now() < deadline);
            model.poll_room();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let round = model.room().unwrap().round.as_ref().unwrap();
        assert_eq!(round.question, redirect);
        assert_eq!(round.kind, rc_core::chat_room::RoundKind::Answers);
        let slots: Vec<_> = round
            .slots
            .iter()
            .map(|slot| slot.participant.as_str())
            .collect();
        assert_eq!(slots, [b.as_str()]);
        assert!(model.room().unwrap().pending_interventions.is_empty());
        let answer_by_b = model.room().unwrap().messages.iter().any(|message| {
            message.author == b && message.reply_to.is_some() && message.text == "part"
        });
        assert!(
            answer_by_b,
            "the queued question was answered at the boundary"
        );
        let saved = std::fs::read_to_string(dir.path().join("rooms").join("room-1.json")).unwrap();
        assert!(saved.contains("\"pending_interventions\":[]"));
    }

    #[test]
    fn a_private_aside_is_refused_while_a_round_is_streaming() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let dir = tempfile::tempdir().unwrap();
        let release = Arc::new(AtomicBool::new(false));
        let mut model = model(dir.path());
        model.set_ai_provider(Some(Arc::new(GatedStream {
            chunks: vec!["x".into()],
            release: release.clone(),
            cancelled: Arc::new(AtomicBool::new(false)),
        })));
        model.open_room();
        let a = model
            .room_add_agent("Anchor", "reviewer", "m1", "Ollama")
            .unwrap();
        let b = model
            .room_add_agent("Bridge", "challenger", "m1", "Ollama")
            .unwrap();
        model.room_session.as_mut().unwrap().bindings.insert(
            a.clone(),
            GenerationBinding::new(None, "ollama", "http://127.0.0.1:11434", "m1").unwrap(),
        );
        model
            .room_send(ComposerChoice::PublicTo(a), "first")
            .unwrap();
        wait_for_partial(&mut model, "x");
        let error = model
            .room_send(ComposerChoice::Private(b), "secret")
            .unwrap_err();
        assert_eq!(error, "room.error.private_intervention");
        assert_eq!(model.room().unwrap().messages.len(), 1);
        assert!(model.room().unwrap().pending_interventions.is_empty());
        release.store(true, Ordering::Release);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while model.room_job_running() {
            assert!(std::time::Instant::now() < deadline);
            model.poll_room();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    #[test]
    fn interrupting_with_a_queued_intervention_starts_its_round() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let dir = tempfile::tempdir().unwrap();
        let release = Arc::new(AtomicBool::new(false));
        let mut model = model(dir.path());
        model.set_ai_provider(Some(Arc::new(GatedStream {
            chunks: vec!["Half ".into()],
            release: release.clone(),
            cancelled: Arc::new(AtomicBool::new(false)),
        })));
        model.open_room();
        let a = model
            .room_add_agent("Anchor", "reviewer", "m1", "Ollama")
            .unwrap();
        let b = model
            .room_add_agent("Bridge", "challenger", "m1", "Ollama")
            .unwrap();
        for id in [&a, &b] {
            model.room_session.as_mut().unwrap().bindings.insert(
                id.clone(),
                GenerationBinding::new(None, "ollama", "http://127.0.0.1:11434", "m1").unwrap(),
            );
        }
        model
            .room_send(ComposerChoice::PublicTo(a.clone()), "first")
            .unwrap();
        wait_for_partial(&mut model, "Half ");
        let next = model
            .room_send(ComposerChoice::PublicTo(b.clone()), "next")
            .unwrap();
        model.room_interrupt().unwrap();
        let partial = model
            .room()
            .unwrap()
            .messages
            .iter()
            .find(|message| message.author == a && message.reply_to.is_some())
            .unwrap();
        assert!(partial.interrupted);
        assert_eq!(partial.text, "Half ");
        assert_eq!(model.room().unwrap().round.as_ref().unwrap().question, next);
        assert_eq!(model.room_current_speaker().as_deref(), Some(b.as_str()));
        wait_for_partial(&mut model, "Half ");
        release.store(true, Ordering::Release);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while model.room_job_running() || model.room_current_speaker().is_some() {
            assert!(std::time::Instant::now() < deadline);
            model.poll_room();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let answer_by_b = model.room().unwrap().messages.iter().any(|message| {
            message.author == b && message.reply_to.is_some() && !message.interrupted
        });
        assert!(answer_by_b, "the queued round completed after the stop");
    }

    #[test]
    fn a_restored_room_with_a_queued_intervention_applies_it_on_continue() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let dir = tempfile::tempdir().unwrap();
        let release = Arc::new(AtomicBool::new(false));
        let mut first = model(dir.path());
        first.set_ai_provider(Some(Arc::new(GatedStream {
            chunks: vec!["partial ".into()],
            release: release.clone(),
            cancelled: Arc::new(AtomicBool::new(false)),
        })));
        first.open_room();
        let a = first
            .room_add_agent("Anchor", "reviewer", "m1", "Ollama")
            .unwrap();
        let b = first
            .room_add_agent("Bridge", "challenger", "m1", "Ollama")
            .unwrap();
        for id in [&a, &b] {
            first.room_session.as_mut().unwrap().bindings.insert(
                id.clone(),
                GenerationBinding::new(None, "ollama", "http://127.0.0.1:11434", "m1").unwrap(),
            );
        }
        first
            .room_send(ComposerChoice::PublicTo(a), "first")
            .unwrap();
        wait_for_partial(&mut first, "partial ");
        let queued = first
            .room_send(ComposerChoice::PublicTo(b.clone()), "queued after restart")
            .unwrap();
        drop(first);
        release.store(true, Ordering::Release);

        let mut second = model(dir.path());
        second.set_ai_provider(Some(Arc::new(Echo)));
        second.open_room();
        assert!(second.room_restored());
        assert_eq!(second.room().unwrap().pending_interventions.len(), 1);
        assert_eq!(
            second.room().unwrap().pending_interventions[0].message,
            queued
        );
        assert!(!second.room_job_running(), "nothing is sent on restore");
        second.room_session.as_mut().unwrap().bindings.insert(
            b.clone(),
            GenerationBinding::new(None, "ollama", "http://127.0.0.1:11434", "m1").unwrap(),
        );
        second.room_resume();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while second.room_job_running() || second.room_current_speaker().is_some() {
            assert!(std::time::Instant::now() < deadline);
            second.poll_room();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let round = second.room().unwrap().round.as_ref().unwrap();
        assert_eq!(round.question, queued);
        assert!(second.room().unwrap().pending_interventions.is_empty());
        let answered = second.room().unwrap().messages.iter().any(|message| {
            message.author == b && message.reply_to.is_some() && message.text == "room answer"
        });
        assert!(answered, "Continue opened the queued round");
    }

    type SeenRequests = Arc<std::sync::Mutex<Vec<(String, Vec<rc_llm::Message>)>>>;

    #[derive(Debug)]
    struct WindowedProvider {
        windows: HashMap<String, u64>,
        max_generated: u64,
        seen: SeenRequests,
        called: Arc<std::sync::atomic::AtomicBool>,
    }

    impl Provider for WindowedProvider {
        fn kind(&self) -> &'static str {
            "ollama"
        }

        fn base_url(&self) -> &str {
            "http://127.0.0.1:11434"
        }

        fn list_models(&self) -> Result<Vec<LlmModel>, LlmError> {
            Ok(Vec::new())
        }

        fn model_details(&self, _model: &str) -> Result<Option<rc_llm::ModelDetails>, LlmError> {
            Ok(Some(rc_llm::ModelDetails {
                capabilities: Vec::new(),
                local_weights: true,
            }))
        }

        fn generation_capabilities(
            &self,
            model: &str,
        ) -> Result<rc_core::generation::GenerationCapabilities, LlmError> {
            let window = self.windows.get(model).copied();
            Ok(rc_core::generation::GenerationCapabilities {
                effective_context: window.map(|tokens| rc_core::generation::ContextCapacity {
                    tokens: std::num::NonZeroU64::new(tokens).unwrap(),
                    source: rc_core::generation::ContextSource::ProviderReported,
                }),
                max_generated: std::num::NonZeroU64::new(self.max_generated),
                ..Default::default()
            })
        }

        fn chat(&self, request: &rc_llm::ChatRequest) -> Result<ChatReply, LlmError> {
            use std::sync::atomic::Ordering;
            self.called.store(true, Ordering::Release);
            self.seen
                .lock()
                .unwrap()
                .push((request.model.clone(), request.messages.clone()));
            Ok(ChatReply {
                content: format!("reply from {}", request.model),
                model: request.model.clone(),
                done_reason: Some("stop".into()),
                prompt_tokens: None,
                answer_tokens: None,
                tool_calls: Vec::new(),
                reasoning: None,
            })
        }
    }

    fn settle_room(model: &mut Model) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while model.room_job_running() || model.room_current_speaker().is_some() {
            assert!(
                std::time::Instant::now() < deadline,
                "the room turn settles"
            );
            model.poll_room();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    #[test]
    fn a_local_room_agent_asks_for_the_models_window_instead_of_4096() {
        #[derive(Debug)]
        struct ContextProvider(Arc<std::sync::Mutex<Vec<Option<u64>>>>);

        impl Provider for ContextProvider {
            fn kind(&self) -> &'static str {
                "ollama"
            }

            fn base_url(&self) -> &str {
                "http://127.0.0.1:11434"
            }

            fn list_models(&self) -> Result<Vec<LlmModel>, LlmError> {
                Ok(Vec::new())
            }

            fn generation_capabilities(
                &self,
                _model: &str,
            ) -> Result<rc_core::generation::GenerationCapabilities, LlmError> {
                use rc_core::generation::{
                    ContextCapacity, ContextSource, GenerationCapabilities, ModelMemory, Support,
                };
                Ok(GenerationCapabilities {
                    architecture_context: std::num::NonZeroU64::new(65_536),
                    effective_context: Some(ContextCapacity {
                        tokens: std::num::NonZeroU64::new(4_096).unwrap(),
                        source: ContextSource::ProviderReported,
                    }),
                    runtime_context: Support::Available(
                        std::num::NonZeroU64::new(4_096).unwrap()
                            ..=std::num::NonZeroU64::new(65_536).unwrap(),
                    ),
                    memory: ModelMemory {
                        weights_bytes: Some(1024 * 1024 * 1024),
                        kv_bytes_per_token: Some(64 * 1024),
                    },
                    ..GenerationCapabilities::default()
                })
            }

            fn chat(&self, request: &rc_llm::ChatRequest) -> Result<ChatReply, LlmError> {
                self.0
                    .lock()
                    .unwrap()
                    .push(request.requested_runtime_context.map(|tokens| tokens.get()));
                Ok(ChatReply {
                    content: "room answer".into(),
                    model: request.model.clone(),
                    done_reason: Some("stop".into()),
                    prompt_tokens: None,
                    answer_tokens: None,
                    tool_calls: Vec::new(),
                    reasoning: None,
                })
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let mut model = model(dir.path());
        model.set_ai_provider(Some(Arc::new(ContextProvider(seen.clone()))));
        model.open_room();
        let a = model
            .room_add_agent("Anchor", "reviewer", "m1", "Ollama")
            .unwrap();
        model.room_session.as_mut().unwrap().bindings.insert(
            a.clone(),
            GenerationBinding::new(None, "ollama", "http://127.0.0.1:11434", "m1").unwrap(),
        );
        model
            .room_send(ComposerChoice::PublicTo(a), "question")
            .unwrap();
        settle_room(&mut model);
        assert_eq!(
            *seen.lock().unwrap(),
            [Some(65_536)],
            "the room turn asks for the model's own window, not 4096"
        );
    }

    #[test]
    fn each_participant_projects_the_shared_history_into_its_own_window() {
        use std::sync::atomic::AtomicBool;
        let dir = tempfile::tempdir().unwrap();
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let called = Arc::new(AtomicBool::new(false));
        let windows = HashMap::from([
            ("small".to_string(), 260u64),
            ("large".to_string(), 100_000u64),
        ]);
        let mut model = model(dir.path());
        model.set_ai_provider(Some(Arc::new(WindowedProvider {
            windows,
            max_generated: 16,
            seen: seen.clone(),
            called: called.clone(),
        })));
        model.open_room();
        let small = model
            .room_add_agent("Anchor", "reviewer", "small", "Ollama")
            .unwrap();
        let large = model
            .room_add_agent("Bridge", "challenger", "large", "Ollama")
            .unwrap();
        for (id, name) in [(&small, "small"), (&large, "large")] {
            model.room_session.as_mut().unwrap().bindings.insert(
                id.clone(),
                GenerationBinding::new(None, "ollama", "http://127.0.0.1:11434", name).unwrap(),
            );
        }
        if let Some(participant) = model
            .room_mut()
            .unwrap()
            .participants
            .iter_mut()
            .find(|participant| participant.id == small)
        {
            participant.instructions = "Answer in three words.".into();
        }
        {
            let room = model.room_mut().unwrap();
            let question = "question ".repeat(12);
            let answer = "answer ".repeat(12);
            for round in 0..4 {
                room.ask(
                    "owner",
                    ComposerChoice::PublicTo(small.clone()),
                    format!("{round} {question}"),
                )
                .unwrap();
                room.commit_reply(&small, format!("{round} {answer}"), None)
                    .unwrap();
            }
        }
        let history_count = model.room().unwrap().messages.len();
        assert_eq!(history_count, 8);

        model
            .room_send(
                ComposerChoice::PublicTo(small.clone()),
                "Final small question",
            )
            .unwrap();
        settle_room(&mut model);
        assert_eq!(
            model.room().unwrap().messages.len(),
            history_count + 2,
            "a projected turn never shrinks the shared room history"
        );
        let small_usage = model.room_context(&small).expect("small usage").clone();
        assert_eq!(small_usage.share.window, 260);
        assert!(small_usage.compacted);
        assert!(small_usage.share.history > 0);
        assert!(small_usage.share.occupied() <= small_usage.share.window);

        model
            .room_send(
                ComposerChoice::PublicTo(large.clone()),
                "Final large question",
            )
            .unwrap();
        settle_room(&mut model);
        let large_usage = model.room_context(&large).expect("large usage").clone();
        assert_eq!(large_usage.share.window, 100_000);
        assert!(!large_usage.compacted);
        assert!(large_usage.share.history > small_usage.share.history);

        let requests = seen.lock().unwrap();
        let small_messages = &requests
            .iter()
            .find(|(model, _)| model == "small")
            .unwrap()
            .1;
        let large_messages = &requests
            .iter()
            .find(|(model, _)| model == "large")
            .unwrap()
            .1;
        assert!(
            small_messages.len() < large_messages.len(),
            "the smaller binding keeps a shorter working view"
        );
        let system = &small_messages[0];
        assert_eq!(system.role, rc_llm::Role::System);
        assert!(system.content.contains("room.instructions_prefix"));
        assert!(system.content.contains("Answer in three words."));
        assert!(
            small_messages
                .iter()
                .any(|message| message.role == rc_llm::Role::Assistant
                    && message.content.contains("answer")),
            "own history stays assistant turns"
        );
        assert!(
            large_messages
                .iter()
                .any(|message| message.content.starts_with("Anchor: 0 answer")),
            "another participant appears as a labelled user turn"
        );
        assert_eq!(
            large_messages.len(),
            1 + history_count + 2 + 1,
            "the larger binding keeps the whole visible history"
        );
        assert!(called.load(std::sync::atomic::Ordering::Acquire));
    }

    #[test]
    fn economic_compression_runs_on_occupancy_but_an_explicit_disabled_profile_skips_it() {
        use rc_core::compression::{EconomicMode, Overrides};
        use std::sync::atomic::AtomicBool;

        for (mode, expected_trigger, expected_digest) in [
            (EconomicMode::Light, CompressionTrigger::Occupancy, true),
            (EconomicMode::Disabled, CompressionTrigger::Disabled, false),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
            let called = Arc::new(AtomicBool::new(false));
            let mut model = model(dir.path());
            model.set_ai_provider(Some(Arc::new(WindowedProvider {
                windows: HashMap::from([("m1".to_string(), 4_000u64)]),
                max_generated: 16,
                seen: seen.clone(),
                called: called.clone(),
            })));
            model.settings.agent.compression.connections.insert(
                "http://127.0.0.1:11434".into(),
                Overrides {
                    mode: Some(mode),
                    trigger_percent: Some(10),
                    target_percent: Some(5),
                    cadence_messages: Some(100),
                    ..Overrides::default()
                },
            );
            model.open_room();
            let a = model
                .room_add_agent("Anchor", "reviewer", "m1", "Ollama")
                .unwrap();
            model.room_session.as_mut().unwrap().bindings.insert(
                a.clone(),
                GenerationBinding::new(None, "ollama", "http://127.0.0.1:11434", "m1").unwrap(),
            );
            {
                let room = model.room_mut().unwrap();
                let text = "detail ".repeat(20);
                for round in 0..9 {
                    room.ask(
                        "owner",
                        ComposerChoice::PublicTo(a.clone()),
                        format!("{round} {text}"),
                    )
                    .unwrap();
                    room.commit_reply(&a, format!("{round} {text}"), None)
                        .unwrap();
                }
            }
            model
                .room_send(ComposerChoice::PublicTo(a.clone()), "final question")
                .unwrap();
            settle_room(&mut model);
            let usage = model.room_context(&a).expect("room usage").clone();
            assert_eq!(usage.compression.mode, mode);
            assert_eq!(usage.compression.trigger, expected_trigger);
            assert_eq!(usage.digest_version.is_some(), expected_digest);
            assert_eq!(usage.compacted, expected_digest);
            assert!(!usage.compression.technical);
        }
    }

    #[test]
    fn technical_compression_protects_room_context_even_when_economic_compression_is_disabled() {
        use rc_core::compression::{EconomicMode, Overrides};
        use std::sync::atomic::AtomicBool;
        for enabled in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
            let called = Arc::new(AtomicBool::new(false));
            let mut model = model(dir.path());
            model.settings.agent.technical_compression.enabled = enabled;
            model.set_ai_provider(Some(Arc::new(WindowedProvider {
                windows: HashMap::from([("m1".to_string(), 1_000u64)]),
                max_generated: 16,
                seen: seen.clone(),
                called,
            })));
            model.settings.agent.compression.connections.insert(
                "http://127.0.0.1:11434".into(),
                Overrides {
                    mode: Some(EconomicMode::Disabled),
                    ..Overrides::default()
                },
            );
            model.open_room();
            let a = model
                .room_add_agent("Anchor", "reviewer", "m1", "Ollama")
                .unwrap();
            model.room_session.as_mut().unwrap().bindings.insert(
                a.clone(),
                GenerationBinding::new(None, "ollama", "http://127.0.0.1:11434", "m1").unwrap(),
            );
            {
                let room = model.room_mut().unwrap();
                let text = "detail ".repeat(20);
                for round in 0..11 {
                    room.ask(
                        "owner",
                        ComposerChoice::PublicTo(a.clone()),
                        format!("{round} {text}"),
                    )
                    .unwrap();
                    room.commit_reply(&a, format!("{round} {text}"), None)
                        .unwrap();
                }
            }
            model
                .room_send(ComposerChoice::PublicTo(a.clone()), "final question")
                .unwrap();
            settle_room(&mut model);
            let usage = model.room_context(&a).expect("room usage").clone();
            assert_eq!(usage.compression.mode, EconomicMode::Disabled);
            if enabled {
                let report = usage.technical.expect("technical compression ran");
                assert!(report.freed_tokens > 0);
                assert!(
                    usage.share.occupied() <= 1_000 * 60 / 100,
                    "technical target occupancy: {}",
                    usage.share.occupied()
                );
                assert!(usage.compacted);
                assert!(usage.compression.technical);
            } else {
                assert_eq!(usage.technical, None);
                assert_eq!(usage.digest_version, None, "no economic digest either");
                assert!(
                    usage.share.occupied() > 1_000 * 60 / 100,
                    "disabled policy kept the fitting history: {}",
                    usage.share.occupied()
                );
                assert!(!usage.compacted);
                assert!(!usage.compression.technical);
            }
        }
    }

    #[test]
    #[ignore = "live local Ollama acceptance; requires the named local models"]
    fn live_three_route_room_answers_in_order() {
        use rc_llm::OllamaProvider;
        let models = [
            ("granite4.1:8b", "reviewer"),
            ("granite4.1:8b", "scribe"),
            ("lfm2.5:latest", "challenger"),
            ("gemma:latest", "verifier"),
        ];
        let dir = tempfile::tempdir().unwrap();
        let mut model = self::model(dir.path());
        model.set_ai_provider(Some(Arc::new(OllamaProvider::new(
            "http://127.0.0.1:11434",
        ))));
        model.open_room();
        let mut ids = Vec::new();
        for (index, (name, role)) in models.iter().enumerate() {
            let label = format!("Live {}", index + 1);
            let id = model.room_add_agent(&label, role, name, "Ollama").unwrap();
            model.room_session.as_mut().unwrap().bindings.insert(
                id.clone(),
                GenerationBinding::new(None, "ollama", "http://127.0.0.1:11434", name).unwrap(),
            );
            ids.push(id);
        }
        model
            .room_send(
                ComposerChoice::AskEveryone,
                "In one short sentence, name one risk of shipping this plan today.",
            )
            .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(900);
        while model.room_job_running() {
            assert!(
                std::time::Instant::now() < deadline,
                "live room turn timed out; notice={:?}",
                model.room_notice()
            );
            model.poll_room();
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
        if let Some(notice) = model.room_notice() {
            panic!("live room turn failed: {notice}");
        }
        let replies: Vec<_> = model
            .room()
            .unwrap()
            .messages
            .iter()
            .filter(|message| message.reply_to.is_some())
            .map(|message| (message.author.clone(), message.text.clone()))
            .collect();
        assert_eq!(
            replies
                .iter()
                .map(|(author, _)| author.as_str())
                .collect::<Vec<_>>(),
            ids.iter().map(String::as_str).collect::<Vec<_>>()
        );
        for (author, text) in &replies {
            eprintln!("{author}: {text}");
            assert!(!text.trim().is_empty());
        }
    }

    #[test]
    fn human_questions_survive_restart_and_answers_stay_linked() {
        let dir = tempfile::tempdir().unwrap();
        let mut first = model(dir.path());
        first.open_room();
        let agent = first
            .room_add_agent("Anchor", "reviewer", "m1", "Ollama")
            .unwrap();
        let question = first
            .room_ask_human(&agent, "Which environment should I target?")
            .unwrap();
        assert_eq!(first.room_pending_human_questions().len(), 1);
        drop(first);

        let mut second = model(dir.path());
        second.open_room();
        assert!(second.room_restored());
        let pending = second.room_pending_human_questions();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].id, question);
        assert_eq!(pending[0].author, agent);
        let answer = second
            .room_answer_human(question, "staging")
            .expect("the owner can answer the restored question");
        assert!(second.room_pending_human_questions().is_empty());
        drop(second);

        let mut third = model(dir.path());
        third.open_room();
        assert!(third.room_pending_human_questions().is_empty());
        let saved = third
            .room()
            .unwrap()
            .messages
            .iter()
            .find(|message| message.id == answer)
            .expect("the answer was persisted");
        assert_eq!(saved.reply_to, Some(question));
        assert_eq!(saved.text, "staging");
    }

    #[test]
    fn three_agents_on_one_model_answer_in_roster_order_once_without_overlap() {
        use std::sync::atomic::AtomicBool;
        let dir = tempfile::tempdir().unwrap();
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let called = Arc::new(AtomicBool::new(false));
        let mut model = model(dir.path());
        model.set_ai_provider(Some(Arc::new(WindowedProvider {
            windows: HashMap::from([("shared".to_string(), 100_000u64)]),
            max_generated: 16,
            seen: seen.clone(),
            called,
        })));
        model.open_room();
        let a = model
            .room_add_agent("Reviewer", "reviewer", "shared", "Ollama")
            .unwrap();
        let b = model
            .room_add_agent("Challenger", "challenger", "shared", "Ollama")
            .unwrap();
        let c = model
            .room_add_agent("Scribe", "scribe", "shared", "Ollama")
            .unwrap();
        for id in [&a, &b, &c] {
            model.room_session.as_mut().unwrap().bindings.insert(
                id.clone(),
                GenerationBinding::new(None, "ollama", "http://127.0.0.1:11434", "shared").unwrap(),
            );
        }
        model
            .room_send(ComposerChoice::AskEveryone, "one round")
            .unwrap();
        settle_room(&mut model);
        let replies: Vec<_> = model
            .room()
            .unwrap()
            .messages
            .iter()
            .filter(|message| message.reply_to.is_some())
            .map(|message| message.author.clone())
            .collect();
        assert_eq!(replies, [a, b, c]);
        assert_eq!(
            model.room().unwrap().round.as_ref().unwrap().state,
            rc_core::chat_room::RoundState::Complete
        );
        assert_eq!(
            seen.lock().unwrap().len(),
            3,
            "one provider call per slot, no extra call after the round returns"
        );
    }

    #[test]
    fn two_room_agents_keep_independent_generation_statistics() {
        use std::sync::atomic::AtomicBool;
        let dir = tempfile::tempdir().unwrap();
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let called = Arc::new(AtomicBool::new(false));
        let mut model = model(dir.path());
        model.set_ai_provider(Some(Arc::new(WindowedProvider {
            windows: HashMap::from([
                ("shared".to_string(), 100_000u64),
                ("other".to_string(), 50_000u64),
            ]),
            max_generated: 16,
            seen,
            called,
        })));
        model.open_room();
        let a = model
            .room_add_agent("Reviewer", "reviewer", "shared", "Ollama")
            .unwrap();
        let b = model
            .room_add_agent("Challenger", "challenger", "other", "Ollama")
            .unwrap();
        for (id, name) in [(&a, "shared"), (&b, "other")] {
            model.room_session.as_mut().unwrap().bindings.insert(
                id.clone(),
                GenerationBinding::new(None, "ollama", "http://127.0.0.1:11434", name).unwrap(),
            );
        }
        model
            .room_send(ComposerChoice::AskEveryone, "one round")
            .unwrap();
        settle_room(&mut model);
        let first = model.room_generation_usage(&a).expect("agent a usage");
        let second = model.room_generation_usage(&b).expect("agent b usage");
        assert_eq!(first.requests, 1);
        assert_eq!(second.requests, 1);
        assert!(first.output.is_some_and(|tokens| tokens > 0));
        assert!(second.output.is_some_and(|tokens| tokens > 0));
        assert_ne!(first.output, second.output);
        assert!(first.rate.is_some());
        assert!(second.rate.is_some());
    }

    #[test]
    fn a_digest_extract_keeps_numbers_constraints_and_source_references() {
        let prior: Vec<RoomPromptLine> = (1..=8)
            .map(|id| RoomPromptLine {
                message: id,
                author: "agent-1".into(),
                author_name: "Anchor".into(),
                self_authored: id % 2 == 0,
                text: format!(
                    "Message {id} covers the options in detail. The decision must keep value {id}42 and never drop the constraint. Another sentence describes background without any cue at all. A final unresolved question asks why this choice matters."
                ),
            })
            .collect();
        let view = RoomTurnView {
            system: "system".into(),
            prior,
            active: Vec::new(),
        };
        let digest = build_room_digest(&view, "fingerprint", 3, 1200).expect("a digest");
        assert_eq!(digest.version, 3);
        assert_eq!(digest.binding, "fingerprint");
        assert_eq!(
            digest.covered_through,
            digest.entries.last().unwrap().message
        );
        assert!(digest.entries.iter().all(|entry| entry.message <= 4));
        assert_eq!(digest.entries.first().unwrap().message, 1);
        assert!(digest.entries.first().unwrap().text.contains("142"));
        assert!(digest.entries.first().unwrap().text.contains("must"));
        assert!(digest.entries.first().unwrap().text.chars().count() <= DIGEST_ENTRY_CHARS);
        let text = render_room_digest(&digest, "digest v{version} through #{through}", &view.prior);
        assert!(text.starts_with("digest v3 through #"));
        assert!(text.contains("[#1 Anchor] "));
        assert!(text.contains("142"));
    }

    #[test]
    fn a_digest_keeps_a_correction_and_the_original_dissent() {
        let texts = [
            "The deployment must use port 8080.",
            "Correction: the deployment must use port 9090, not 8080.",
            "Dissent: I still believe port 8080 was the approved value.",
            "Plain background detail without any signal at all.",
            "Another plain background detail.",
            "Tail detail one.",
            "Tail detail two.",
            "Tail detail three.",
            "Tail detail four.",
        ];
        let prior: Vec<RoomPromptLine> = texts
            .iter()
            .enumerate()
            .map(|(index, text)| RoomPromptLine {
                message: index as u64 + 1,
                author: "agent-1".into(),
                author_name: "Anchor".into(),
                self_authored: false,
                text: (*text).to_string(),
            })
            .collect();
        let view = RoomTurnView {
            system: "system".into(),
            prior,
            active: Vec::new(),
        };
        let digest = build_room_digest(&view, "fingerprint", 1, 4000).expect("a digest");
        let text = render_room_digest(&digest, "digest v{version} through #{through}", &view.prior);
        assert!(text.contains("9090"), "the correction survives: {text}");
        assert!(text.contains("Dissent"), "the objection survives: {text}");
        assert!(
            text.contains("8080"),
            "the original number is citable: {text}"
        );
    }

    #[test]
    fn a_digest_is_reused_for_newer_messages_and_dropped_on_a_binding_change() {
        use std::sync::atomic::AtomicBool;
        let dir = tempfile::tempdir().unwrap();
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let called = Arc::new(AtomicBool::new(false));
        let windows = HashMap::from([
            ("small".to_string(), 1350u64),
            ("small2".to_string(), 1350u64),
        ]);
        let mut model = model(dir.path());
        model.set_ai_provider(Some(Arc::new(WindowedProvider {
            windows,
            max_generated: 16,
            seen: seen.clone(),
            called,
        })));
        model.open_room();
        let agent = model
            .room_add_agent("Anchor", "reviewer", "small", "Ollama")
            .unwrap();
        model.room_session.as_mut().unwrap().bindings.insert(
            agent.clone(),
            GenerationBinding::new(None, "ollama", "http://127.0.0.1:11434", "small").unwrap(),
        );
        {
            let room = model.room_mut().unwrap();
            for round in 0..12 {
                let question = format!(
                    "Message {round} covers options in detail. The decision must keep value {round}42 and never drop the constraint. omitted-background-{round} contains plain details with no signal. A final unresolved question asks why this choice matters."
                );
                let answer = format!(
                    "Answer {round} also covers options in detail and must keep value {round}42 unchanged. omitted-background-a-{round} contains plain details with no signal. A final unresolved question asks why this choice matters."
                );
                room.ask("owner", ComposerChoice::PublicTo(agent.clone()), question)
                    .unwrap();
                room.commit_reply(&agent, answer, None).unwrap();
            }
        }
        assert_eq!(model.room().unwrap().messages.len(), 24);

        model
            .room_send(ComposerChoice::PublicTo(agent.clone()), "First question")
            .unwrap();
        settle_room(&mut model);
        let usage = model.room_context(&agent).expect("context").clone();
        assert!(usage.compacted);
        let digest = model
            .room()
            .unwrap()
            .digest(&agent)
            .expect("a saved digest")
            .clone();
        assert_eq!(digest.version, 1);
        assert_eq!(usage.digest_version, Some(1));
        assert_eq!(usage.digest_covered_through, Some(digest.covered_through));
        assert_eq!(
            digest.covered_through,
            digest.entries.last().unwrap().message
        );
        assert!(digest.covered_through >= 5);
        let first = &digest.entries[0];
        assert_eq!(first.message, 1);
        assert!(first.text.contains("042"));
        assert!(first.text.contains("must"));
        assert!(!first.text.contains("omitted-background-0"));
        assert!(
            digest
                .entries
                .iter()
                .all(|entry| entry.text.chars().count() <= DIGEST_ENTRY_CHARS)
        );
        let saved = std::fs::read_to_string(dir.path().join("rooms").join("room-1.json")).unwrap();
        assert!(saved.contains("\"digests\""));
        assert!(saved.contains("\"covered_through\""));
        assert!(!saved.contains("http://"));

        let requests = seen.lock().unwrap();
        let first_messages = &requests
            .iter()
            .find(|(model, _)| model == "small")
            .unwrap()
            .1;
        let digest_messages: Vec<&rc_llm::Message> = first_messages
            .iter()
            .filter(|message| message.content.contains("room.digest_header"))
            .collect();
        assert_eq!(digest_messages.len(), 1);
        assert!(
            digest_messages[0].content.contains("[#1 "),
            "the digest names its source message and author"
        );
        let combined = first_messages
            .iter()
            .map(|message| message.content.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(!combined.contains("omitted-background-0"));
        assert!(combined.contains("omitted-background-11"));
        assert!(!first_messages[1..].iter().any(|message| message.content == "Message 0 covers options in detail. The decision must keep value 042 and never drop the constraint. omitted-background-0 contains plain details with no signal. A final unresolved question asks why this choice matters."));
        drop(requests);

        model
            .room_send(ComposerChoice::PublicTo(agent.clone()), "Second question")
            .unwrap();
        settle_room(&mut model);
        let reused = model.room().unwrap().digest(&agent).unwrap().clone();
        assert_eq!(
            reused.version, 1,
            "newer messages are sent, not re-digested"
        );
        assert_eq!(reused.covered_through, digest.covered_through);
        let usage = model.room_context(&agent).unwrap();
        assert_eq!(usage.digest_version, Some(1));
        let requests = seen.lock().unwrap();
        let second_messages = &requests
            .iter()
            .filter(|(model, _)| model == "small")
            .nth(1)
            .unwrap()
            .1;
        let combined = second_messages
            .iter()
            .map(|message| message.content.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert_eq!(combined.matches("room.digest_header").count(), 1);
        assert!(!combined.contains("omitted-background-0"));
        assert!(combined.contains("omitted-background-11"));
        drop(requests);

        let changed_binding =
            GenerationBinding::new(None, "ollama", "http://127.0.0.1:11434", "small2").unwrap();
        assert_ne!(
            binding_fingerprint(&changed_binding),
            binding_fingerprint(
                &GenerationBinding::new(None, "ollama", "http://127.0.0.1:11434", "small").unwrap()
            )
        );
        model
            .room_session
            .as_mut()
            .unwrap()
            .bindings
            .insert(agent.clone(), changed_binding);
        model
            .room_send(ComposerChoice::PublicTo(agent.clone()), "Third question")
            .unwrap();
        settle_room(&mut model);
        let rebuilt = model
            .room()
            .unwrap()
            .digest(&agent)
            .expect("a digest for the new binding")
            .clone();
        assert_ne!(rebuilt.binding, digest.binding);
        assert_eq!(
            rebuilt.version, 1,
            "the old digest was discarded, not extended"
        );
        assert_eq!(model.room_context(&agent).unwrap().digest_version, Some(1));
    }

    #[test]
    fn a_saved_digest_survives_restart_and_keeps_its_source_references() {
        let dir = tempfile::tempdir().unwrap();
        let mut first = model(dir.path());
        first.open_room();
        let agent = first
            .room_add_agent("Anchor", "reviewer", "small", "Ollama")
            .unwrap();
        first
            .room_send(ComposerChoice::PublicTo(agent.clone()), "persist digest")
            .unwrap();
        let digest = RoomDigest {
            version: 2,
            binding: "fingerprint".into(),
            covered_through: 1,
            entries: vec![DigestEntry {
                message: 1,
                author: "owner".into(),
                text: "persist digest".into(),
            }],
        };
        first
            .room_mut()
            .unwrap()
            .set_digest(&agent, digest.clone())
            .unwrap();
        first.persist_room();
        drop(first);

        let mut second = model(dir.path());
        second.open_room();
        let restored = second
            .room()
            .unwrap()
            .digest(&agent)
            .expect("digest restored from disk");
        assert_eq!(restored, &digest);
        assert!(
            second
                .room()
                .unwrap()
                .digest_is_valid(&agent, "fingerprint")
        );
        assert!(
            !second
                .room()
                .unwrap()
                .digest_is_valid(&agent, "other-binding")
        );
    }

    #[test]
    fn one_participants_digest_never_carries_another_agents_private_history() {
        use std::sync::atomic::AtomicBool;
        let dir = tempfile::tempdir().unwrap();
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let called = Arc::new(AtomicBool::new(false));
        let windows = HashMap::from([
            ("small-a".to_string(), 450u64),
            ("small-b".to_string(), 450u64),
        ]);
        let mut model = model(dir.path());
        model.set_ai_provider(Some(Arc::new(WindowedProvider {
            windows,
            max_generated: 16,
            seen: seen.clone(),
            called,
        })));
        model.open_room();
        let a = model
            .room_add_agent("Anchor", "reviewer", "small-a", "Ollama")
            .unwrap();
        let b = model
            .room_add_agent("Bridge", "challenger", "small-b", "Ollama")
            .unwrap();
        for (id, name) in [(&a, "small-a"), (&b, "small-b")] {
            model.room_session.as_mut().unwrap().bindings.insert(
                id.clone(),
                GenerationBinding::new(None, "ollama", "http://127.0.0.1:11434", name).unwrap(),
            );
        }
        {
            let room = model.room_mut().unwrap();
            room.ask(
                "owner",
                ComposerChoice::Private(a.clone()),
                "secret marker keep this private constraint 7 with several extra words for the digest",
            )
            .unwrap();
            room.commit_reply(
                &a,
                "private answer secret marker must keep 7 and remains between us only",
                None,
            )
            .unwrap();
            for round in 0..4 {
                room.ask(
                    "owner",
                    ComposerChoice::PublicTo(b.clone()),
                    format!("public question {round} ").repeat(18),
                )
                .unwrap();
                room.commit_reply(&b, format!("public answer {round} ").repeat(18), None)
                    .unwrap();
            }
        }
        let question_to_a = format!("final question to the first agent{}", " detail".repeat(30));
        model
            .room_send(ComposerChoice::PublicTo(a.clone()), &question_to_a)
            .unwrap();
        settle_room(&mut model);
        let a_digest = model
            .room()
            .unwrap()
            .digest(&a)
            .expect("agent a digest")
            .clone();
        // A public answer to the same agent may not use its earlier private aside (nor carry it
        // into a digest), even though the agent was allowed to read it in the private turn.
        assert!(
            a_digest
                .entries
                .iter()
                .all(|entry| !entry.text.contains("secret marker"))
        );
        assert!(
            a_digest.entries.iter().all(|entry| entry.message >= 3),
            "private messages 1 and 2 are excluded from a public-turn digest"
        );
        assert!(model.room_context(&a).unwrap().compacted);

        let question_to_b = format!("final question to the second agent{}", " detail".repeat(30));
        model
            .room_send(ComposerChoice::PublicTo(b.clone()), &question_to_b)
            .unwrap();
        settle_room(&mut model);
        let b_digest = model
            .room()
            .unwrap()
            .digest(&b)
            .expect("agent b digest")
            .clone();
        assert!(
            b_digest
                .entries
                .iter()
                .all(|entry| !entry.text.contains("secret marker"))
        );
        assert!(
            b_digest.entries.iter().all(|entry| entry.message >= 3),
            "private messages 1 and 2 are outside agent b's view"
        );
        assert!(model.room_context(&b).unwrap().compacted);

        let requests = seen.lock().unwrap();
        let a_text = requests
            .iter()
            .find(|(model, _)| model == "small-a")
            .unwrap()
            .1
            .iter()
            .map(|message| message.content.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        let b_text = requests
            .iter()
            .find(|(model, _)| model == "small-b")
            .unwrap()
            .1
            .iter()
            .map(|message| message.content.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(!a_text.contains("secret marker"));
        assert!(!a_text.contains("private answer"));
        assert!(!b_text.contains("secret marker"));
        assert!(!b_text.contains("private answer"));
    }

    #[test]
    fn an_unknown_room_window_refuses_before_sending() {
        use std::sync::atomic::AtomicBool;
        let dir = tempfile::tempdir().unwrap();
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let called = Arc::new(AtomicBool::new(false));
        let mut model = model(dir.path());
        model.set_ai_provider(Some(Arc::new(WindowedProvider {
            windows: HashMap::new(),
            max_generated: 16,
            seen: seen.clone(),
            called: called.clone(),
        })));
        model.open_room();
        let a = model
            .room_add_agent("Anchor", "reviewer", "m1", "Ollama")
            .unwrap();
        model.room_session.as_mut().unwrap().bindings.insert(
            a.clone(),
            GenerationBinding::new(None, "ollama", "http://127.0.0.1:11434", "m1").unwrap(),
        );
        model
            .room_send(ComposerChoice::PublicTo(a.clone()), "question")
            .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while model.room_job_running() {
            assert!(std::time::Instant::now() < deadline);
            model.poll_room();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(model.room_notice(), Some("room.context_unknown"));
        assert!(!called.load(std::sync::atomic::Ordering::Acquire));
        assert!(seen.lock().unwrap().is_empty());
        assert_eq!(model.room().unwrap().messages.len(), 1);
        assert_eq!(model.room_current_speaker().as_deref(), Some(a.as_str()));
        assert!(model.room_context(&a).is_none());
    }

    #[test]
    fn a_room_question_that_cannot_fit_the_window_is_refused_before_sending() {
        use std::sync::atomic::AtomicBool;
        let dir = tempfile::tempdir().unwrap();
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let called = Arc::new(AtomicBool::new(false));
        let mut model = model(dir.path());
        model.set_ai_provider(Some(Arc::new(WindowedProvider {
            windows: HashMap::from([("m1".to_string(), 8u64)]),
            max_generated: 16,
            seen: seen.clone(),
            called: called.clone(),
        })));
        model.open_room();
        // An explicit Disabled profile skips optional economic work, never the technical fit.
        model.settings.agent.compression.connections.insert(
            "http://127.0.0.1:11434".into(),
            rc_core::compression::Overrides {
                mode: Some(rc_core::compression::EconomicMode::Disabled),
                ..rc_core::compression::Overrides::default()
            },
        );
        let a = model
            .room_add_agent("Anchor", "reviewer", "m1", "Ollama")
            .unwrap();
        model.room_session.as_mut().unwrap().bindings.insert(
            a.clone(),
            GenerationBinding::new(None, "ollama", "http://127.0.0.1:11434", "m1").unwrap(),
        );
        model
            .room_send(ComposerChoice::PublicTo(a.clone()), "question")
            .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while model.room_job_running() {
            assert!(std::time::Instant::now() < deadline);
            model.poll_room();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(model.room_notice(), Some("ai.chat.context_turn_too_large"));
        assert!(!called.load(std::sync::atomic::Ordering::Acquire));
        assert!(seen.lock().unwrap().is_empty());
        assert_eq!(model.room().unwrap().messages.len(), 1);
        assert_eq!(model.room_current_speaker().as_deref(), Some(a.as_str()));
    }
}
