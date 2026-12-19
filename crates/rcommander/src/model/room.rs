//! The desktop room session for CHAT.2a.
//!
//! The rules live in `rc_core::chat_room`; this module owns one room for the application, builds
//! its roster from the configured model bindings and routes the composer's stable choice. It does
//! not dispatch a provider yet: the current speaker is shown and can be passed while the next
//! slices add provider turns. Nothing here grants access or opens a workspace.

use super::Model;
use crate::model::chat::Speaker;
use rc_core::chat_room::{
    Audience, ComposerChoice, Participant, ParticipantId, ParticipantKind, Room, RoomError,
};

#[derive(Clone, Debug, Default)]
pub struct RoomSession {
    pub room: Room,
    pub open: bool,
}

impl Model {
    /// Open the room, building its roster from configured model bindings the first time.
    pub fn open_room(&mut self) {
        if self.room_session.is_none() {
            let mut room = Room::new("room-1");
            let owner = self.t("room.owner");
            room.add_participant(Participant::owner("owner", owner))
                .ok();
            for (index, binding) in (1..).zip(self.chat_generation_bindings().into_iter().take(8)) {
                let id = format!("agent-{index}");
                room.add_participant(Participant::new(
                    id,
                    binding.name(),
                    "agent",
                    binding.name(),
                    binding.provider(),
                    false,
                ))
                .ok();
            }
            self.room_session = Some(RoomSession { room, open: true });
            self.show_room_window = true;
        } else if let Some(session) = &mut self.room_session {
            session.open = true;
            self.show_room_window = true;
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
        session
            .room
            .ask("owner", choice, text)
            .map_err(|error| self.room_error(error))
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
        session
            .room
            .discuss("owner", text)
            .map_err(|error| self.room_error(error))
    }

    /// Record an agent's readiness in the active discussion. A pass is not assent.
    pub fn room_set_ready(&mut self, id: &str, ready: bool) -> Result<bool, String> {
        let Some(session) = &mut self.room_session else {
            return Err(self.t("room.not_open"));
        };
        session
            .room
            .set_ready(id, ready, "")
            .map_err(|error| self.room_error(error))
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
            .map_err(|error| self.room_error(error))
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
        Ok(id)
    }

    pub fn room_set_muted(&mut self, id: &str, muted: bool) -> Result<(), String> {
        let Some(session) = &mut self.room_session else {
            return Err(self.t("room.not_open"));
        };
        session
            .room
            .set_muted(id, muted)
            .map_err(|error| self.room_error(error))
    }

    pub fn room_set_paused(&mut self, id: &str, paused: bool) -> Result<(), String> {
        let Some(session) = &mut self.room_session else {
            return Err(self.t("room.not_open"));
        };
        session
            .room
            .set_paused(id, paused)
            .map_err(|error| self.room_error(error))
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

#[cfg(test)]
mod tests {
    use super::*;
    use rc_core::chat_room::Audience;
    use rc_core::config::Settings;
    use rc_core::location::Location;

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
}
