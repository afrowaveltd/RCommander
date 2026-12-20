//! Headless room foundations for CHAT.2a.
//!
//! A room is an ordered set of stable participants, a message log that stores the audience and the
//! requested respondent separately, and at most one active round with one floor. This module owns
//! the rules only: who may see a message, who is asked, and which slot may commit a reply. It does
//! not call a provider, read a workspace, approve disclosure or write a recovery record — those
//! stay with the callers that already own them.
//!
//! The first slice deliberately supports a public question to one participant, a question to
//! everyone and a private message. `Discuss together` and agent requests enter the same round model
//! later; they are not claimed here.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};

/// A stable participant identity. A display name may change; this may not.
pub type ParticipantId = String;

/// Who may read a message.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Audience {
    /// Every authorized participant in the room.
    Public,
    /// The listed participants, plus the sender. Nobody else, including a later participant.
    Private(Vec<ParticipantId>),
}

impl Audience {
    pub fn includes(&self, participant: &str) -> bool {
        match self {
            Audience::Public => true,
            Audience::Private(list) => list.iter().any(|id| id == participant),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ParticipantKind {
    Owner,
    #[default]
    Agent,
}

/// One seated participant, with the evidence a person needs to tell two instances apart.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Participant {
    pub id: ParticipantId,
    #[serde(default)]
    pub kind: ParticipantKind,
    pub name: String,
    pub role: String,
    pub model: String,
    pub provider: String,
    pub local: bool,
    /// Not offered a slot and not addressed by `Ask everyone`.
    pub muted: bool,
    /// Temporarily unavailable; a round does not wait for a paused participant.
    pub paused: bool,
    /// Instructions are this participant's own; they are never room history for another agent.
    pub instructions: String,
}

impl Participant {
    pub fn new(
        id: impl Into<ParticipantId>,
        name: impl Into<String>,
        role: impl Into<String>,
        model: impl Into<String>,
        provider: impl Into<String>,
        local: bool,
    ) -> Self {
        Self {
            id: id.into(),
            kind: ParticipantKind::Agent,
            name: name.into(),
            role: role.into(),
            model: model.into(),
            provider: provider.into(),
            local,
            muted: false,
            paused: false,
            instructions: String::new(),
        }
    }

    /// The owner is a reader and author, never a slot; only agents are offered the floor.
    pub fn eligible(&self) -> bool {
        self.kind == ParticipantKind::Agent && !self.muted && !self.paused
    }

    pub fn owner(id: impl Into<ParticipantId>, name: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            kind: ParticipantKind::Owner,
            name: name.into(),
            role: "owner".into(),
            model: String::new(),
            provider: String::new(),
            local: true,
            muted: false,
            paused: false,
            instructions: String::new(),
        }
    }
}

/// What the composer asked for, resolved to participant IDs before sending.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ComposerChoice {
    /// A public question whose only respondent is the named participant.
    PublicTo(ParticipantId),
    /// A public question to every eligible participant, in roster order.
    AskEveryone,
    /// A private message whose only reader is the recipient (and the sender).
    Private(ParticipantId),
}

/// A committed message. `audience` and `respondent` are independent: a public question still has a
/// named respondent, and a private question may be answered by its recipient only.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomMessage {
    pub id: u64,
    pub author: ParticipantId,
    pub audience: Audience,
    pub respondent: Option<ParticipantId>,
    pub reply_to: Option<u64>,
    pub round: Option<u64>,
    pub text: String,
    /// True when the owner stopped the speaker and this is the kept partial text.
    #[serde(default)]
    pub interrupted: bool,
}

impl RoomMessage {
    pub fn visible_to(&self, participant: &str) -> bool {
        self.audience.includes(participant)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SlotState {
    Pending,
    Speaking,
    Final,
    Passed,
    /// The owner stopped this turn; any text that arrived is kept and labelled interrupted.
    Interrupted,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoundSlot {
    pub participant: ParticipantId,
    pub state: SlotState,
    /// The one final reply committed for this slot. A second completion is refused.
    pub reply: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoundState {
    Running,
    Complete,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoundKind {
    #[default]
    Answers,
    /// A readiness gate before shared work. Readiness is assent; a pass or timeout is not.
    Discussion,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Readiness {
    pub participant: ParticipantId,
    pub ready: bool,
    pub note: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomRound {
    pub id: u64,
    /// The question revision the roster and answers belong to.
    pub question_revision: u64,
    pub question: u64,
    pub slots: Vec<RoundSlot>,
    pub next: usize,
    pub state: RoundState,
    #[serde(default)]
    pub kind: RoundKind,
    /// One signal per eligible agent for a discussion; empty for an answer round.
    #[serde(default)]
    pub readiness: Vec<Readiness>,
}

impl RoomRound {
    pub fn current(&self) -> Option<&RoundSlot> {
        if self.state != RoundState::Running {
            return None;
        }
        self.slots.get(self.next)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum RoomError {
    #[error("the participant is not in this room: {0}")]
    UnknownParticipant(String),
    #[error("the participant is muted or paused: {0}")]
    Ineligible(String),
    #[error("a participant id is already in use: {0}")]
    DuplicateParticipant(String),
    #[error("no participant is eligible for this question")]
    EmptyRoster,
    #[error("another round is already running")]
    RoundRunning,
    #[error("the round is unknown or already complete")]
    RoundClosed,
    #[error("the slot belongs to another participant")]
    WrongSlot,
    #[error("this slot already committed its final reply")]
    DuplicateReply,
    #[error("a private message needs a recipient other than its sender")]
    EmptyPrivateAudience,
    #[error("a private message cannot be queued into a running round")]
    PrivateIntervention,
    #[error("a digest reference is missing, outside its range, or not readable by the participant")]
    InvalidDigest,
    #[error("the room has no owner to ask")]
    NoOwner,
    #[error("only the owner may answer a question for the human")]
    NotOwner,
    #[error("the question for the human is unknown or was not addressed to the owner")]
    UnknownHumanQuestion,
}

/// What a queued public intervention will open at the next turn boundary.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PendingKind {
    Answer(ComposerChoice),
    Discuss,
}

/// A public question recorded while another round was running.
///
/// The message is already in the transcript. At the next turn boundary the current round
/// closes and this question opens a fresh round with priority over the remaining slots.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingIntervention {
    pub message: u64,
    pub author: ParticipantId,
    pub kind: PendingKind,
}

/// One bounded excerpt in a participant's private digest, referencing its source message.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DigestEntry {
    pub message: u64,
    pub author: ParticipantId,
    pub text: String,
}

/// One participant's versioned extract of older room history it may read.
///
/// The digest is private to that participant and bound to one provider binding; a binding
/// change or a missing/unreadable source invalidates it instead of being carried forward.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomDigest {
    pub version: u64,
    /// Opaque fingerprint of the binding this digest was built for, never a URL or secret.
    pub binding: String,
    /// Highest source message id covered by this digest.
    pub covered_through: u64,
    pub entries: Vec<DigestEntry>,
}

/// A room: stable participants, a message log and at most one active round.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Room {
    pub id: String,
    pub participants: Vec<Participant>,
    pub messages: Vec<RoomMessage>,
    pub round: Option<RoomRound>,
    /// Public interventions recorded during a running round, oldest first.
    #[serde(default)]
    pub pending_interventions: Vec<PendingIntervention>,
    /// Per-participant private digests of older visible history.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub digests: BTreeMap<ParticipantId, RoomDigest>,
    next_message: u64,
    next_round: u64,
    next_revision: u64,
}

impl Room {
    pub fn new(id: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            next_message: 1,
            next_round: 1,
            next_revision: 1,
            ..Self::default()
        }
    }

    /// Add a participant at the end of the roster. IDs are stable and unique.
    pub fn add_participant(&mut self, participant: Participant) -> Result<(), RoomError> {
        if self
            .participants
            .iter()
            .any(|existing| existing.id == participant.id)
        {
            return Err(RoomError::DuplicateParticipant(participant.id));
        }
        self.participants.push(participant);
        Ok(())
    }

    /// Remove a participant. Their past public messages stay; their private messages stay private
    /// to the remaining listed audience and the sender, so removing a reader cannot widen access.
    pub fn remove_participant(&mut self, id: &str) -> Result<(), RoomError> {
        let before = self.participants.len();
        self.participants.retain(|participant| participant.id != id);
        if self.participants.len() == before {
            return Err(RoomError::UnknownParticipant(id.to_string()));
        }
        self.digests.remove(id);
        Ok(())
    }

    pub fn digest(&self, participant: &str) -> Option<&RoomDigest> {
        self.digests.get(participant)
    }

    /// True when the digest was built for this binding and every source is still readable.
    pub fn digest_is_valid(&self, participant: &str, binding: &str) -> bool {
        let Some(digest) = self.digests.get(participant) else {
            return false;
        };
        digest.binding == binding && self.digest_references_valid(participant, digest)
    }

    /// Verify every source reference before atomically replacing this participant's digest.
    pub fn set_digest(&mut self, participant: &str, digest: RoomDigest) -> Result<(), RoomError> {
        self.require_participant(participant)?;
        if digest.binding.is_empty() || !self.digest_references_valid(participant, &digest) {
            return Err(RoomError::InvalidDigest);
        }
        self.digests.insert(participant.to_string(), digest);
        Ok(())
    }

    pub fn remove_digest(&mut self, participant: &str) -> Option<RoomDigest> {
        self.digests.remove(participant)
    }

    fn digest_references_valid(&self, participant: &str, digest: &RoomDigest) -> bool {
        if digest.covered_through == 0 || digest.entries.is_empty() {
            return false;
        }
        let Some(last) = digest.entries.last() else {
            return false;
        };
        if last.message != digest.covered_through {
            return false;
        }
        let mut previous = 0;
        for entry in &digest.entries {
            if entry.message <= previous || entry.message > digest.covered_through {
                return false;
            }
            let Some(message) = self
                .messages
                .iter()
                .find(|message| message.id == entry.message)
            else {
                return false;
            };
            if message.author != entry.author || !message.audience.includes(participant) {
                return false;
            }
            previous = entry.message;
        }
        true
    }

    pub fn participant(&self, id: &str) -> Option<&Participant> {
        self.participants
            .iter()
            .find(|participant| participant.id == id)
    }

    /// Move a participant in the roster. The order is the `Ask everyone` order.
    pub fn reorder(&mut self, id: &str, to: usize) -> Result<(), RoomError> {
        let from = self
            .participants
            .iter()
            .position(|participant| participant.id == id)
            .ok_or_else(|| RoomError::UnknownParticipant(id.to_string()))?;
        let participant = self.participants.remove(from);
        let to = to.min(self.participants.len());
        self.participants.insert(to, participant);
        Ok(())
    }

    pub fn set_muted(&mut self, id: &str, muted: bool) -> Result<(), RoomError> {
        let participant = self
            .participants
            .iter_mut()
            .find(|participant| participant.id == id)
            .ok_or_else(|| RoomError::UnknownParticipant(id.to_string()))?;
        participant.muted = muted;
        Ok(())
    }

    pub fn set_paused(&mut self, id: &str, paused: bool) -> Result<(), RoomError> {
        let participant = self
            .participants
            .iter_mut()
            .find(|participant| participant.id == id)
            .ok_or_else(|| RoomError::UnknownParticipant(id.to_string()))?;
        participant.paused = paused;
        Ok(())
    }

    /// The public log only. A private exchange never enters a public digest.
    pub fn public_messages(&self) -> impl Iterator<Item = &RoomMessage> {
        self.messages
            .iter()
            .filter(|message| matches!(message.audience, Audience::Public))
    }

    /// Commit the owner's question and open its round.
    ///
    /// The audience and the requested respondent are resolved from stable IDs here, once. Quoted
    /// text, code or a document cannot schedule a reply because only this call starts a round.
    pub fn ask(
        &mut self,
        author: &str,
        choice: ComposerChoice,
        text: impl Into<String>,
    ) -> Result<u64, RoomError> {
        self.require_participant(author)?;
        if self
            .round
            .as_ref()
            .is_some_and(|round| round.state == RoundState::Running)
        {
            return Err(RoomError::RoundRunning);
        }
        let revision = self.next_revision;
        self.next_revision += 1;
        let (audience, respondent, roster) = match &choice {
            ComposerChoice::PublicTo(target) => {
                self.require_agent(target)?;
                (Audience::Public, Some(target.clone()), vec![target.clone()])
            }
            ComposerChoice::Private(target) => {
                self.require_agent(target)?;
                if target == author {
                    return Err(RoomError::EmptyPrivateAudience);
                }
                let mut readers = vec![author.to_string(), target.clone()];
                let mut seen = HashSet::new();
                readers.retain(|reader| seen.insert(reader.clone()));
                (
                    Audience::Private(readers),
                    Some(target.clone()),
                    vec![target.clone()],
                )
            }
            ComposerChoice::AskEveryone => {
                let roster: Vec<ParticipantId> = self
                    .participants
                    .iter()
                    .filter(|participant| participant.eligible())
                    .map(|participant| participant.id.clone())
                    .collect();
                if roster.is_empty() {
                    return Err(RoomError::EmptyRoster);
                }
                (Audience::Public, None, roster)
            }
        };
        let message = self.push_message(author, audience, respondent, None, None, text.into());
        let round = RoomRound {
            id: self.next_round,
            question_revision: revision,
            question: message,
            slots: roster
                .into_iter()
                .map(|participant| RoundSlot {
                    participant,
                    state: SlotState::Pending,
                    reply: None,
                })
                .collect(),
            next: 0,
            state: RoundState::Running,
            kind: RoundKind::Answers,
            readiness: Vec::new(),
        };
        self.next_round += 1;
        self.messages
            .iter_mut()
            .find(|candidate| candidate.id == message)
            .expect("the question was just pushed")
            .round = Some(round.id);
        self.round = Some(round);
        Ok(message)
    }

    /// Ask the human owner a public question without opening an agent round.
    ///
    /// The message is addressed to the owner in `respondent` and records no agent slots, so no
    /// agent can answer on the human's behalf. `answer_human` links the owner's reply back to the
    /// question. This is the headless protocol; the GUI entry point remains separate.
    pub fn ask_human(&mut self, author: &str, text: impl Into<String>) -> Result<u64, RoomError> {
        self.require_participant(author)?;
        if self
            .round
            .as_ref()
            .is_some_and(|round| round.state == RoundState::Running)
        {
            return Err(RoomError::RoundRunning);
        }
        let owner = self
            .participants
            .iter()
            .find(|participant| participant.kind == ParticipantKind::Owner)
            .map(|participant| participant.id.clone())
            .ok_or(RoomError::NoOwner)?;
        Ok(self.push_message(
            author,
            Audience::Public,
            Some(owner),
            None,
            None,
            text.into(),
        ))
    }

    /// The owner's reply to a question for the human, linked to that question.
    pub fn answer_human(
        &mut self,
        owner: &str,
        question: u64,
        text: impl Into<String>,
    ) -> Result<u64, RoomError> {
        let participant = self
            .participant(owner)
            .ok_or_else(|| RoomError::UnknownParticipant(owner.to_string()))?;
        if participant.kind != ParticipantKind::Owner {
            return Err(RoomError::NotOwner);
        }
        let question_message = self
            .messages
            .iter()
            .find(|message| message.id == question)
            .filter(|message| message.respondent.as_deref() == Some(owner))
            .cloned()
            .ok_or(RoomError::UnknownHumanQuestion)?;
        let author = question_message.author;
        Ok(self.push_message(
            owner,
            Audience::Public,
            Some(author),
            Some(question),
            None,
            text.into(),
        ))
    }

    /// The owner participant, if the room has one.
    pub fn owner(&self) -> Option<&Participant> {
        self.participants
            .iter()
            .find(|participant| participant.kind == ParticipantKind::Owner)
    }

    /// Questions for the human that have no owner answer yet, oldest first.
    pub fn pending_human_questions(&self) -> Vec<&RoomMessage> {
        let Some(owner) = self.owner() else {
            return Vec::new();
        };
        let answered: HashSet<u64> = self
            .messages
            .iter()
            .filter(|message| message.author == owner.id)
            .filter_map(|message| message.reply_to)
            .collect();
        self.messages
            .iter()
            .filter(|message| {
                message.respondent.as_deref() == Some(owner.id.as_str())
                    && message.author != owner.id
                    && !answered.contains(&message.id)
            })
            .collect()
    }

    /// Open a public discussion-readiness gate.
    ///
    /// Every eligible agent gets one readiness signal. The round completes only when every agent
    /// explicitly marks itself ready; a pass, a timeout or silence is not assent. A new question
    /// after completion starts a fresh gate, so a material change cannot inherit old readiness.
    pub fn discuss(&mut self, author: &str, text: impl Into<String>) -> Result<u64, RoomError> {
        self.require_participant(author)?;
        if self
            .round
            .as_ref()
            .is_some_and(|round| round.state == RoundState::Running)
        {
            return Err(RoomError::RoundRunning);
        }
        let roster: Vec<ParticipantId> = self
            .participants
            .iter()
            .filter(|participant| participant.eligible())
            .map(|participant| participant.id.clone())
            .collect();
        if roster.is_empty() {
            return Err(RoomError::EmptyRoster);
        }
        let revision = self.next_revision;
        self.next_revision += 1;
        let message = self.push_message(author, Audience::Public, None, None, None, text.into());
        let round = RoomRound {
            id: self.next_round,
            question_revision: revision,
            question: message,
            slots: Vec::new(),
            next: 0,
            state: RoundState::Running,
            kind: RoundKind::Discussion,
            readiness: roster
                .into_iter()
                .map(|participant| Readiness {
                    participant,
                    ready: false,
                    note: String::new(),
                })
                .collect(),
        };
        self.next_round += 1;
        self.messages
            .iter_mut()
            .find(|candidate| candidate.id == message)
            .expect("the question was just pushed")
            .round = Some(round.id);
        self.round = Some(round);
        Ok(message)
    }

    /// Record one participant's readiness. The return value is `true` when every agent is ready.
    pub fn set_ready(
        &mut self,
        participant: &str,
        ready: bool,
        note: impl Into<String>,
    ) -> Result<bool, RoomError> {
        if self.participant(participant).is_none() {
            return Err(RoomError::UnknownParticipant(participant.to_string()));
        }
        if !self
            .participant(participant)
            .is_some_and(Participant::eligible)
        {
            return Err(RoomError::Ineligible(participant.to_string()));
        }
        let round = self.round.as_mut().ok_or(RoomError::RoundClosed)?;
        if round.kind != RoundKind::Discussion || round.state == RoundState::Complete {
            return Err(RoomError::RoundClosed);
        }
        let signal = round
            .readiness
            .iter_mut()
            .find(|signal| signal.participant == participant)
            .ok_or_else(|| RoomError::UnknownParticipant(participant.to_string()))?;
        signal.ready = ready;
        signal.note = note.into();
        let all_ready = round.readiness.iter().all(|signal| signal.ready);
        if all_ready {
            round.state = RoundState::Complete;
        }
        Ok(all_ready)
    }

    /// The participant whose turn it is, or `None` when the round is complete.
    pub fn current_speaker(&self) -> Option<&ParticipantId> {
        self.round
            .as_ref()
            .and_then(RoomRound::current)
            .map(|slot| &slot.participant)
    }

    /// Mark the current slot as speaking. It may be called once per slot; a completed slot cannot
    /// reopen and a different participant cannot take the floor.
    pub fn begin_speaking(&mut self, participant: &str) -> Result<(), RoomError> {
        let round = self.round.as_mut().ok_or(RoomError::RoundClosed)?;
        if round.state == RoundState::Complete {
            return Err(RoomError::RoundClosed);
        }
        let slot = round
            .slots
            .get_mut(round.next)
            .ok_or(RoomError::RoundClosed)?;
        if slot.participant != participant {
            return Err(RoomError::WrongSlot);
        }
        match slot.state {
            SlotState::Pending => {
                slot.state = SlotState::Speaking;
                Ok(())
            }
            SlotState::Speaking => Ok(()),
            SlotState::Final | SlotState::Passed | SlotState::Interrupted => {
                Err(RoomError::DuplicateReply)
            }
        }
    }

    /// Commit the one final reply for the current slot.
    ///
    /// A reply may only come from the current slot's participant, only once, and only while the
    /// round is running. Late chunks and duplicate completions are refused rather than appended.
    pub fn commit_reply(
        &mut self,
        participant: &str,
        text: impl Into<String>,
        reply_to: Option<u64>,
    ) -> Result<u64, RoomError> {
        let round = self.round.as_ref().ok_or(RoomError::RoundClosed)?;
        // A slot that already committed or passed cannot be reopened, even after the round ended.
        if let Some(slot) = round
            .slots
            .iter()
            .find(|slot| slot.participant == participant)
            && matches!(
                slot.state,
                SlotState::Final | SlotState::Passed | SlotState::Interrupted
            )
        {
            return Err(RoomError::DuplicateReply);
        }
        if round.state == RoundState::Complete {
            return Err(RoomError::RoundClosed);
        }
        let slot = round.current().ok_or(RoomError::RoundClosed)?;
        if slot.participant != participant {
            return Err(RoomError::WrongSlot);
        }
        let audience = self
            .messages
            .iter()
            .find(|message| message.id == round.question)
            .map(|question| question.audience.clone())
            .unwrap_or(Audience::Public);
        let reply_to = reply_to.or(Some(round.question));
        let id = self.push_message(
            participant,
            audience,
            Some(participant.to_string()),
            reply_to,
            Some(round.id),
            text.into(),
        );
        let round = self.round.as_mut().expect("the round is still active");
        round.slots[round.next].state = SlotState::Final;
        round.slots[round.next].reply = Some(id);
        advance_round(round);
        Ok(id)
    }

    /// Stop the current speaker's turn and keep whatever text already arrived.
    ///
    /// The kept text is committed once and marked interrupted; empty text records no message.
    /// The slot is consumed and the round closes, so pressing stop sends nothing further and a
    /// late completion from the stopped stream is refused.
    pub fn interrupt(
        &mut self,
        participant: &str,
        partial: impl Into<String>,
    ) -> Result<Option<u64>, RoomError> {
        let round = self.round.as_ref().ok_or(RoomError::RoundClosed)?;
        if round.state == RoundState::Complete {
            return Err(RoomError::RoundClosed);
        }
        let slot = round.current().ok_or(RoomError::RoundClosed)?;
        if slot.participant != participant {
            return Err(RoomError::WrongSlot);
        }
        if matches!(
            slot.state,
            SlotState::Final | SlotState::Passed | SlotState::Interrupted
        ) {
            return Err(RoomError::DuplicateReply);
        }
        let question = round.question;
        let round_id = round.id;
        let audience = self
            .messages
            .iter()
            .find(|message| message.id == question)
            .map(|question| question.audience.clone())
            .unwrap_or(Audience::Public);
        let text = partial.into();
        let reply = if text.is_empty() {
            None
        } else {
            let id = self.push_message(
                participant,
                audience,
                Some(participant.to_string()),
                Some(question),
                Some(round_id),
                text,
            );
            if let Some(message) = self.messages.iter_mut().find(|message| message.id == id) {
                message.interrupted = true;
            }
            Some(id)
        };
        let round = self.round.as_mut().expect("the round is still active");
        round.slots[round.next].state = SlotState::Interrupted;
        round.slots[round.next].reply = reply;
        round.state = RoundState::Complete;
        Ok(reply)
    }

    /// True while a round is open.
    pub fn round_running(&self) -> bool {
        self.round
            .as_ref()
            .is_some_and(|round| round.state == RoundState::Running)
    }

    /// Record a public intervention immediately while another round is running.
    ///
    /// The question appears in the transcript at once. At the next turn boundary the current
    /// round closes and this question opens a fresh round ahead of the remaining slots. A
    /// private message is refused here so it cannot silently change the public goal.
    pub fn intervene(
        &mut self,
        author: &str,
        choice: ComposerChoice,
        text: impl Into<String>,
    ) -> Result<u64, RoomError> {
        self.require_participant(author)?;
        if !self.round_running() {
            return Err(RoomError::RoundClosed);
        }
        let (audience, respondent) = match &choice {
            ComposerChoice::PublicTo(target) => {
                self.require_agent(target)?;
                (Audience::Public, Some(target.clone()))
            }
            ComposerChoice::AskEveryone => {
                self.eligible_roster()?;
                (Audience::Public, None)
            }
            ComposerChoice::Private(_) => return Err(RoomError::PrivateIntervention),
        };
        let message = self.push_message(author, audience, respondent, None, None, text.into());
        self.pending_interventions.push(PendingIntervention {
            message,
            author: author.to_string(),
            kind: PendingKind::Answer(choice),
        });
        Ok(message)
    }

    /// Record a public discussion-readiness question while another round is running.
    pub fn intervene_discuss(
        &mut self,
        author: &str,
        text: impl Into<String>,
    ) -> Result<u64, RoomError> {
        self.require_participant(author)?;
        if !self.round_running() {
            return Err(RoomError::RoundClosed);
        }
        self.eligible_roster()?;
        let message = self.push_message(author, Audience::Public, None, None, None, text.into());
        self.pending_interventions.push(PendingIntervention {
            message,
            author: author.to_string(),
            kind: PendingKind::Discuss,
        });
        Ok(message)
    }

    /// Close any running round and open the oldest queued intervention as a fresh round.
    ///
    /// Returns the new round's question message id, or `None` when no intervention is waiting.
    /// An intervention that can no longer run (for example its target was muted) is dropped and
    /// its error returned, so it cannot block later boundaries.
    pub fn apply_next_intervention(&mut self) -> Result<Option<u64>, RoomError> {
        let Some(pending) = self.pending_interventions.first().cloned() else {
            return Ok(None);
        };
        let (slots, readiness, kind) = match &pending.kind {
            PendingKind::Answer(ComposerChoice::PublicTo(target)) => {
                if let Err(error) = self.require_agent(target) {
                    self.pending_interventions.remove(0);
                    return Err(error);
                }
                (
                    vec![RoundSlot {
                        participant: target.clone(),
                        state: SlotState::Pending,
                        reply: None,
                    }],
                    Vec::new(),
                    RoundKind::Answers,
                )
            }
            PendingKind::Answer(ComposerChoice::AskEveryone) => match self.eligible_roster() {
                Ok(roster) => (
                    roster
                        .into_iter()
                        .map(|participant| RoundSlot {
                            participant,
                            state: SlotState::Pending,
                            reply: None,
                        })
                        .collect(),
                    Vec::new(),
                    RoundKind::Answers,
                ),
                Err(error) => {
                    self.pending_interventions.remove(0);
                    return Err(error);
                }
            },
            PendingKind::Answer(ComposerChoice::Private(_)) => {
                self.pending_interventions.remove(0);
                return Err(RoomError::PrivateIntervention);
            }
            PendingKind::Discuss => match self.eligible_roster() {
                Ok(roster) => (
                    Vec::new(),
                    roster
                        .into_iter()
                        .map(|participant| Readiness {
                            participant,
                            ready: false,
                            note: String::new(),
                        })
                        .collect(),
                    RoundKind::Discussion,
                ),
                Err(error) => {
                    self.pending_interventions.remove(0);
                    return Err(error);
                }
            },
        };
        self.pending_interventions.remove(0);
        if let Some(round) = &mut self.round
            && round.state == RoundState::Running
        {
            round.state = RoundState::Complete;
        }
        let revision = self.next_revision;
        self.next_revision += 1;
        let round = RoomRound {
            id: self.next_round,
            question_revision: revision,
            question: pending.message,
            slots,
            next: 0,
            state: RoundState::Running,
            kind,
            readiness,
        };
        self.next_round += 1;
        if let Some(message) = self
            .messages
            .iter_mut()
            .find(|message| message.id == pending.message)
        {
            message.round = Some(round.id);
        }
        self.round = Some(round);
        Ok(Some(pending.message))
    }

    fn eligible_roster(&self) -> Result<Vec<ParticipantId>, RoomError> {
        let roster: Vec<ParticipantId> = self
            .participants
            .iter()
            .filter(|participant| participant.eligible())
            .map(|participant| participant.id.clone())
            .collect();
        if roster.is_empty() {
            return Err(RoomError::EmptyRoster);
        }
        Ok(roster)
    }

    /// The current slot declines. A pass consumes the slot and is not assent.
    pub fn pass(&mut self, participant: &str) -> Result<(), RoomError> {
        let round = self.round.as_mut().ok_or(RoomError::RoundClosed)?;
        if round.state == RoundState::Complete {
            return Err(RoomError::RoundClosed);
        }
        let slot = round
            .slots
            .get_mut(round.next)
            .ok_or(RoomError::RoundClosed)?;
        if slot.participant != participant {
            return Err(RoomError::WrongSlot);
        }
        if matches!(slot.state, SlotState::Final | SlotState::Interrupted) {
            return Err(RoomError::DuplicateReply);
        }
        slot.state = SlotState::Passed;
        advance_round(round);
        Ok(())
    }

    fn push_message(
        &mut self,
        author: &str,
        audience: Audience,
        respondent: Option<ParticipantId>,
        reply_to: Option<u64>,
        round: Option<u64>,
        text: String,
    ) -> u64 {
        let id = self.next_message;
        self.next_message += 1;
        self.messages.push(RoomMessage {
            id,
            author: author.to_string(),
            audience,
            respondent,
            reply_to,
            round,
            text,
            interrupted: false,
        });
        id
    }

    fn require_participant(&self, id: &str) -> Result<(), RoomError> {
        if self.participant(id).is_none() {
            return Err(RoomError::UnknownParticipant(id.to_string()));
        }
        Ok(())
    }

    fn require_agent(&self, id: &str) -> Result<(), RoomError> {
        let participant = self
            .participant(id)
            .ok_or_else(|| RoomError::UnknownParticipant(id.to_string()))?;
        if participant.kind != ParticipantKind::Agent {
            return Err(RoomError::Ineligible(id.to_string()));
        }
        if !participant.eligible() {
            return Err(RoomError::Ineligible(id.to_string()));
        }
        Ok(())
    }
}

fn advance_round(round: &mut RoomRound) {
    round.next += 1;
    if round.next >= round.slots.len() {
        round.state = RoundState::Complete;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn room() -> Room {
        let mut room = Room::new("room-1");
        room.add_participant(Participant::new(
            "agent-a",
            "Anchor",
            "reviewer",
            "deepseek:8b",
            "Ollama",
            true,
        ))
        .unwrap();
        room.add_participant(Participant::new(
            "agent-b",
            "Bridge",
            "challenger",
            "deepseek:8b",
            "DeepSeek API",
            false,
        ))
        .unwrap();
        room.add_participant(Participant::new(
            "agent-c", "Clerk", "scribe", "gemma:2b", "Strata", true,
        ))
        .unwrap();
        room
    }

    #[test]
    fn a_public_question_to_one_agent_has_one_respondent() {
        let mut room = room();
        let question = room
            .ask(
                "agent-a",
                ComposerChoice::PublicTo("agent-b".into()),
                "check this",
            )
            .unwrap();
        let message = room.messages.iter().find(|m| m.id == question).unwrap();
        assert_eq!(message.audience, Audience::Public);
        assert_eq!(message.respondent.as_deref(), Some("agent-b"));
        assert_eq!(room.current_speaker().map(String::as_str), Some("agent-b"));
        assert!(message.visible_to("agent-c"));
    }

    #[test]
    fn ask_everyone_uses_roster_order_and_one_slot_each() {
        let mut room = room();
        room.ask("agent-a", ComposerChoice::AskEveryone, "thoughts?")
            .unwrap();
        let round = room.round.as_ref().unwrap();
        assert_eq!(
            round
                .slots
                .iter()
                .map(|slot| slot.participant.as_str())
                .collect::<Vec<_>>(),
            ["agent-a", "agent-b", "agent-c"]
        );
        for expected in ["agent-a", "agent-b", "agent-c"] {
            assert_eq!(room.current_speaker().map(String::as_str), Some(expected));
            room.begin_speaking(expected).unwrap();
            room.commit_reply(expected, "a point", None).unwrap();
        }
        assert_eq!(room.round.as_ref().unwrap().state, RoundState::Complete);
        assert!(room.current_speaker().is_none());
    }

    #[test]
    fn a_private_message_is_invisible_to_the_other_participants_and_to_the_public_digest() {
        let mut room = room();
        let question = room
            .ask(
                "agent-a",
                ComposerChoice::Private("agent-b".into()),
                "just between us",
            )
            .unwrap();
        let message = room.messages.iter().find(|m| m.id == question).unwrap();
        assert!(message.visible_to("agent-a"));
        assert!(message.visible_to("agent-b"));
        assert!(!message.visible_to("agent-c"));
        assert!(room.public_messages().next().is_none());
        room.commit_reply("agent-b", "private answer", None)
            .unwrap();
        assert!(room.messages.iter().all(|m| !m.visible_to("agent-c")));
    }

    #[test]
    fn a_slot_has_one_final_reply_and_late_or_duplicate_completions_are_refused() {
        let mut room = room();
        room.ask("agent-a", ComposerChoice::AskEveryone, "answer")
            .unwrap();
        assert_eq!(
            room.commit_reply("agent-b", "wrong speaker", None),
            Err(RoomError::WrongSlot)
        );
        room.commit_reply("agent-a", "first", None).unwrap();
        assert_eq!(
            room.commit_reply("agent-a", "second", None),
            Err(RoomError::DuplicateReply)
        );
        let replies: Vec<_> = room
            .messages
            .iter()
            .filter(|m| m.author == "agent-a" && m.reply_to.is_some())
            .collect();
        assert_eq!(replies.len(), 1);
    }

    #[test]
    fn a_pass_consumes_the_slot_and_is_not_an_answer() {
        let mut room = room();
        room.ask("agent-a", ComposerChoice::AskEveryone, "anyone?")
            .unwrap();
        room.pass("agent-a").unwrap();
        assert_eq!(room.current_speaker().map(String::as_str), Some("agent-b"));
        let first = room.round.as_ref().unwrap().slots[0].clone();
        assert_eq!(first.state, SlotState::Passed);
        assert!(first.reply.is_none());
    }

    #[test]
    fn a_muted_or_paused_participant_is_not_offered_a_slot() {
        let mut room = room();
        room.set_muted("agent-a", true).unwrap();
        room.set_paused("agent-c", true).unwrap();
        room.ask("agent-b", ComposerChoice::AskEveryone, "anyone?")
            .unwrap();
        let round = room.round.as_ref().unwrap();
        assert_eq!(round.slots.len(), 1);
        assert_eq!(round.slots[0].participant, "agent-b");
    }

    #[test]
    fn a_discussion_needs_every_agent_ready_and_silence_is_not_assent() {
        let mut room = room();
        room.discuss("agent-a", "can we start?").unwrap();
        assert_eq!(room.round.as_ref().unwrap().kind, RoundKind::Discussion);
        assert_eq!(room.current_speaker(), None);
        assert!(!room.set_ready("agent-a", true, "").unwrap());
        assert!(!room.set_ready("agent-b", true, "").unwrap());
        assert_eq!(room.round.as_ref().unwrap().state, RoundState::Running);
        // A pass or timeout is not readiness.
        assert!(room.pass("agent-c").is_err());
        assert!(room.set_ready("agent-c", true, "").unwrap());
        assert_eq!(room.round.as_ref().unwrap().state, RoundState::Complete);
    }

    #[test]
    fn a_new_discussion_does_not_inherit_old_readiness() {
        let mut room = room();
        room.discuss("agent-a", "first").unwrap();
        for id in ["agent-a", "agent-b", "agent-c"] {
            room.set_ready(id, true, "").unwrap();
        }
        room.ask(
            "agent-a",
            ComposerChoice::PublicTo("agent-b".into()),
            "a question",
        )
        .unwrap();
        room.pass("agent-b").unwrap();
        room.discuss("agent-a", "second").unwrap();
        assert!(
            room.round
                .as_ref()
                .unwrap()
                .readiness
                .iter()
                .all(|signal| !signal.ready)
        );
    }

    #[test]
    fn a_question_for_the_human_opens_no_agent_slot_and_the_owner_answer_is_linked() {
        let mut room = room();
        room.add_participant(Participant::owner("owner", "You"))
            .unwrap();
        let question = room
            .ask_human("agent-a", "Which environment should I target?")
            .unwrap();
        let message = room
            .messages
            .iter()
            .find(|message| message.id == question)
            .unwrap();
        assert_eq!(message.respondent.as_deref(), Some("owner"));
        assert!(
            room.round.is_none(),
            "the human's question is not an agent round"
        );
        assert_eq!(
            room.answer_human("agent-a", question, "staging"),
            Err(RoomError::NotOwner)
        );
        let answer = room.answer_human("owner", question, "staging").unwrap();
        let answer = room
            .messages
            .iter()
            .find(|message| message.id == answer)
            .unwrap();
        assert_eq!(answer.author, "owner");
        assert_eq!(answer.reply_to, Some(question));
        assert_eq!(answer.respondent.as_deref(), Some("agent-a"));
    }

    #[test]
    fn answered_human_questions_leave_the_pending_list() {
        let mut room = room();
        room.add_participant(Participant::owner("owner", "You"))
            .unwrap();
        let first = room.ask_human("agent-a", "first?").unwrap();
        let second = room.ask_human("agent-b", "second?").unwrap();
        assert_eq!(room.pending_human_questions().len(), 2);
        room.answer_human("owner", first, "answer").unwrap();
        let pending = room.pending_human_questions();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].id, second);
    }

    #[test]
    fn a_paused_member_cannot_produce_false_consensus() {
        let mut room = room();
        room.discuss("agent-a", "ready?").unwrap();
        assert!(!room.set_ready("agent-a", true, "").unwrap());
        assert!(!room.set_ready("agent-b", true, "").unwrap());
        room.set_paused("agent-c", true).unwrap();
        assert_eq!(
            room.set_ready("agent-c", true, ""),
            Err(RoomError::Ineligible("agent-c".into()))
        );
        assert_eq!(room.round.as_ref().unwrap().state, RoundState::Running);
    }

    #[test]
    fn a_late_reader_does_not_join_a_running_round_and_reordering_applies_next() {
        let mut room = room();
        room.add_participant(Participant::owner("owner", "You"))
            .unwrap();
        room.ask("owner", ComposerChoice::AskEveryone, "first")
            .unwrap();
        room.add_participant(Participant::new(
            "agent-d", "Late", "observer", "m", "Ollama", true,
        ))
        .unwrap();
        room.reorder("agent-c", 0).unwrap();
        let round = room.round.as_ref().unwrap();
        assert_eq!(
            round
                .slots
                .iter()
                .map(|slot| slot.participant.as_str())
                .collect::<Vec<_>>(),
            ["agent-a", "agent-b", "agent-c"],
            "a running roster is fixed; a late reader or reorder changes only the next round"
        );
        for id in ["agent-a", "agent-b", "agent-c"] {
            room.commit_reply(id, "answer", None).unwrap();
        }
        room.ask("owner", ComposerChoice::AskEveryone, "second")
            .unwrap();
        let round = room.round.as_ref().unwrap();
        assert_eq!(
            round
                .slots
                .iter()
                .map(|slot| slot.participant.as_str())
                .collect::<Vec<_>>(),
            ["agent-c", "agent-a", "agent-b", "agent-d"]
        );
    }

    #[test]
    fn the_owner_is_a_reader_and_author_but_never_a_slot() {
        let mut room = room();
        room.add_participant(Participant::owner("owner", "You"))
            .unwrap();
        room.ask("owner", ComposerChoice::AskEveryone, "thoughts?")
            .unwrap();
        let round = room.round.as_ref().unwrap();
        assert!(round.slots.iter().all(|slot| slot.participant != "owner"));

        let mut second = self::room();
        second
            .add_participant(Participant::owner("owner", "You"))
            .unwrap();
        assert_eq!(
            second.ask("owner", ComposerChoice::PublicTo("owner".into()), "me?"),
            Err(RoomError::Ineligible("owner".into()))
        );
    }

    #[test]
    fn duplicate_ids_are_refused_and_roles_travel_with_the_instance() {
        let mut room = room();
        let duplicate = Participant::new(
            "agent-b",
            "Another Bridge",
            "writer",
            "deepseek:8b",
            "DeepSeek API",
            false,
        );
        assert_eq!(
            room.add_participant(duplicate),
            Err(RoomError::DuplicateParticipant("agent-b".into()))
        );
        assert_eq!(room.participant("agent-b").unwrap().role, "challenger");
    }
    #[test]
    fn a_room_serializes_with_its_audience_and_active_round() {
        let mut room = room();
        room.ask(
            "agent-a",
            ComposerChoice::Private("agent-b".into()),
            "aside",
        )
        .unwrap();
        let encoded = serde_json::to_string(&room).unwrap();
        let restored: Room = serde_json::from_str(&encoded).unwrap();
        assert_eq!(restored, room);
        assert_eq!(
            restored.current_speaker().map(String::as_str),
            Some("agent-b")
        );
    }

    #[test]
    fn interrupting_the_speaker_keeps_the_partial_labelled_and_closes_the_round() {
        let mut room = room();
        room.ask("agent-a", ComposerChoice::AskEveryone, "what do you think?")
            .unwrap();
        room.begin_speaking("agent-a").unwrap();
        let reply = room.interrupt("agent-a", "half an ans").unwrap();
        let reply = reply.expect("partial text is kept");
        let message = room
            .messages
            .iter()
            .find(|message| message.id == reply)
            .unwrap();
        assert_eq!(message.text, "half an ans");
        assert!(
            message.interrupted,
            "the kept partial is labelled interrupted"
        );
        assert_eq!(message.author, "agent-a");
        assert_eq!(message.audience, Audience::Public);

        let round = room.round.as_ref().unwrap();
        assert_eq!(
            round.state,
            RoundState::Complete,
            "stop sends nothing further"
        );
        assert_eq!(round.slots[0].state, SlotState::Interrupted);
        assert_eq!(round.slots[0].reply, Some(reply));
        assert_eq!(round.slots[1].state, SlotState::Pending);

        assert_eq!(
            room.commit_reply("agent-a", "late completion", None),
            Err(RoomError::DuplicateReply)
        );
        assert!(room.pass("agent-a").is_err());

        let encoded = serde_json::to_string(&room).unwrap();
        let restored: Room = serde_json::from_str(&encoded).unwrap();
        assert_eq!(restored, room);
        let stored = restored
            .messages
            .iter()
            .find(|message| message.id == reply)
            .unwrap();
        assert!(stored.interrupted);

        // The owner can open a fresh round after stopping.
        room.ask(
            "agent-a",
            ComposerChoice::PublicTo("agent-b".into()),
            "again",
        )
        .unwrap();
        assert_eq!(room.current_speaker().map(String::as_str), Some("agent-b"));
    }

    #[test]
    fn interrupting_without_text_records_no_empty_message_and_consumes_the_slot() {
        let mut room = room();
        let question = room
            .ask(
                "agent-a",
                ComposerChoice::PublicTo("agent-b".into()),
                "answer",
            )
            .unwrap();
        room.begin_speaking("agent-b").unwrap();
        assert_eq!(room.interrupt("agent-b", "").unwrap(), None);
        assert_eq!(room.messages.len(), 1);
        assert_eq!(room.messages[0].id, question);
        let round = room.round.as_ref().unwrap();
        assert_eq!(round.state, RoundState::Complete);
        assert_eq!(round.slots[0].state, SlotState::Interrupted);
        assert_eq!(round.slots[0].reply, None);
    }

    #[test]
    fn interrupting_another_participant_or_after_the_turn_ended_is_refused() {
        let mut room = room();
        room.ask(
            "agent-a",
            ComposerChoice::PublicTo("agent-a".into()),
            "answer",
        )
        .unwrap();
        assert_eq!(
            room.interrupt("agent-b", "not my turn"),
            Err(RoomError::WrongSlot)
        );
        room.commit_reply("agent-a", "final", None).unwrap();
        assert_eq!(
            room.interrupt("agent-a", "too late"),
            Err(RoomError::RoundClosed)
        );
    }

    #[test]
    fn a_public_intervention_is_recorded_immediately_and_opens_a_fresh_round_at_the_boundary() {
        let mut room = room();
        room.add_participant(Participant::owner("owner", "You"))
            .unwrap();
        room.ask("owner", ComposerChoice::AskEveryone, "first")
            .unwrap();
        let first_round = room.round.as_ref().unwrap().id;
        room.begin_speaking("agent-a").unwrap();

        let redirect = room
            .intervene(
                "owner",
                ComposerChoice::PublicTo("agent-b".into()),
                "redirect",
            )
            .unwrap();
        let message = room
            .messages
            .iter()
            .find(|message| message.id == redirect)
            .unwrap();
        assert_eq!(message.text, "redirect");
        assert_eq!(message.audience, Audience::Public);
        assert_eq!(message.respondent.as_deref(), Some("agent-b"));
        assert_eq!(message.round, None, "it is not part of the running round");
        assert_eq!(room.pending_interventions.len(), 1);
        let running = room.round.as_ref().unwrap();
        assert_eq!(running.id, first_round);
        assert_eq!(running.state, RoundState::Running);

        let encoded = serde_json::to_string(&room).unwrap();
        let restored: Room = serde_json::from_str(&encoded).unwrap();
        assert_eq!(restored, room);

        assert_eq!(room.apply_next_intervention().unwrap(), Some(redirect));
        assert!(room.pending_interventions.is_empty());
        let fresh = room.round.as_ref().unwrap();
        assert_ne!(fresh.id, first_round, "a fresh round was opened");
        assert_eq!(fresh.question, redirect);
        assert_eq!(fresh.kind, RoundKind::Answers);
        let slots: Vec<_> = fresh
            .slots
            .iter()
            .map(|slot| slot.participant.as_str())
            .collect();
        assert_eq!(slots, ["agent-b"]);
        assert_eq!(room.current_speaker().map(String::as_str), Some("agent-b"));
        assert_eq!(
            room.messages
                .iter()
                .find(|message| message.id == redirect)
                .unwrap()
                .round,
            Some(fresh.id)
        );

        let second = room
            .intervene(
                "owner",
                ComposerChoice::PublicTo("agent-c".into()),
                "then this",
            )
            .unwrap();
        assert_eq!(room.apply_next_intervention().unwrap(), Some(second));
        let fresh = room.round.as_ref().unwrap();
        assert_eq!(fresh.question, second);
        assert_eq!(room.current_speaker().map(String::as_str), Some("agent-c"));
    }

    #[test]
    fn a_private_aside_is_refused_during_a_running_round() {
        let mut room = room();
        room.add_participant(Participant::owner("owner", "You"))
            .unwrap();
        room.ask("owner", ComposerChoice::PublicTo("agent-a".into()), "first")
            .unwrap();
        assert_eq!(
            room.intervene("owner", ComposerChoice::Private("agent-b".into()), "secret",),
            Err(RoomError::PrivateIntervention)
        );
        assert_eq!(room.messages.len(), 1);
        assert!(room.pending_interventions.is_empty());
    }

    #[test]
    fn a_queued_discussion_opens_a_readiness_gate_at_the_boundary() {
        let mut room = room();
        room.add_participant(Participant::owner("owner", "You"))
            .unwrap();
        room.ask("owner", ComposerChoice::PublicTo("agent-a".into()), "first")
            .unwrap();
        let discuss = room.intervene_discuss("owner", "let us discuss").unwrap();
        assert_eq!(room.apply_next_intervention().unwrap(), Some(discuss));
        let fresh = room.round.as_ref().unwrap();
        assert_eq!(fresh.kind, RoundKind::Discussion);
        assert_eq!(fresh.question, discuss);
        assert!(fresh.slots.is_empty());
        assert_eq!(fresh.readiness.len(), 3);
        assert!(fresh.readiness.iter().all(|signal| !signal.ready));
        assert!(room.pending_interventions.is_empty());
    }

    #[test]
    fn an_invalid_intervention_is_dropped_at_the_boundary_without_closing_the_round() {
        let mut room = room();
        room.add_participant(Participant::owner("owner", "You"))
            .unwrap();
        room.ask("owner", ComposerChoice::PublicTo("agent-a".into()), "first")
            .unwrap();
        room.intervene(
            "owner",
            ComposerChoice::PublicTo("agent-b".into()),
            "redirect",
        )
        .unwrap();
        room.set_muted("agent-b", true).unwrap();
        assert_eq!(
            room.apply_next_intervention(),
            Err(RoomError::Ineligible("agent-b".into()))
        );
        assert!(room.pending_interventions.is_empty());
        assert_eq!(
            room.round.as_ref().unwrap().state,
            RoundState::Running,
            "the original round stays as it was"
        );
    }

    #[test]
    fn an_intervention_needs_a_running_round() {
        let mut room = room();
        room.add_participant(Participant::owner("owner", "You"))
            .unwrap();
        assert_eq!(
            room.intervene(
                "owner",
                ComposerChoice::PublicTo("agent-a".into()),
                "too early"
            ),
            Err(RoomError::RoundClosed)
        );
        assert!(room.apply_next_intervention().unwrap().is_none());
    }

    #[test]
    fn a_digest_is_accepted_only_with_readable_ordered_sources() {
        let mut room = room();
        room.add_participant(Participant::owner("owner", "You"))
            .unwrap();
        room.ask(
            "owner",
            ComposerChoice::PublicTo("agent-a".into()),
            "question",
        )
        .unwrap();
        room.commit_reply("agent-a", "answer", None).unwrap();
        room.ask("owner", ComposerChoice::Private("agent-b".into()), "secret")
            .unwrap();
        let digest = RoomDigest {
            version: 1,
            binding: "fp-1".into(),
            covered_through: 2,
            entries: vec![
                DigestEntry {
                    message: 1,
                    author: "owner".into(),
                    text: "question".into(),
                },
                DigestEntry {
                    message: 2,
                    author: "agent-a".into(),
                    text: "answer".into(),
                },
            ],
        };
        assert_eq!(room.set_digest("agent-a", digest.clone()), Ok(()));
        assert!(room.digest_is_valid("agent-a", "fp-1"));
        assert!(!room.digest_is_valid("agent-a", "fp-2"));
        let encoded = serde_json::to_string(&room).unwrap();
        let restored: Room = serde_json::from_str(&encoded).unwrap();
        assert_eq!(restored, room);
        assert_eq!(restored.digest("agent-a"), Some(&digest));

        let wrong_author = RoomDigest {
            version: 2,
            binding: "fp-1".into(),
            covered_through: 1,
            entries: vec![DigestEntry {
                message: 1,
                author: "agent-b".into(),
                text: "question".into(),
            }],
        };
        assert_eq!(
            room.set_digest("agent-a", wrong_author),
            Err(RoomError::InvalidDigest)
        );
        let wrong_order = RoomDigest {
            version: 2,
            binding: "fp-1".into(),
            covered_through: 2,
            entries: vec![
                DigestEntry {
                    message: 2,
                    author: "agent-a".into(),
                    text: "answer".into(),
                },
                DigestEntry {
                    message: 1,
                    author: "owner".into(),
                    text: "question".into(),
                },
            ],
        };
        assert_eq!(
            room.set_digest("agent-a", wrong_order),
            Err(RoomError::InvalidDigest)
        );
        let private_to_other = RoomDigest {
            version: 2,
            binding: "fp-1".into(),
            covered_through: 3,
            entries: vec![DigestEntry {
                message: 3,
                author: "owner".into(),
                text: "secret".into(),
            }],
        };
        assert_eq!(
            room.set_digest("agent-a", private_to_other),
            Err(RoomError::InvalidDigest)
        );
        assert_eq!(
            room.digest("agent-a"),
            Some(&digest),
            "the valid digest stays"
        );
    }

    #[test]
    fn removing_a_participant_drops_its_digest() {
        let mut room = room();
        room.add_participant(Participant::owner("owner", "You"))
            .unwrap();
        room.ask(
            "owner",
            ComposerChoice::PublicTo("agent-a".into()),
            "question",
        )
        .unwrap();
        room.set_digest(
            "agent-a",
            RoomDigest {
                version: 1,
                binding: "fp".into(),
                covered_through: 1,
                entries: vec![DigestEntry {
                    message: 1,
                    author: "owner".into(),
                    text: "question".into(),
                }],
            },
        )
        .unwrap();
        assert!(room.digest("agent-a").is_some());
        room.remove_participant("agent-a").unwrap();
        assert!(room.digest("agent-a").is_none());
    }
}
