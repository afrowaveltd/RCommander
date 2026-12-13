//! Which conversation is private, and what switching to a public one would disclose.
//!
//! A conversation becomes private when **local evidence enters it**: a selected original that the
//! application read for the model, or clipboard text the user imported. The state is owned here,
//! by the application, and is never derived from model text, a visible delimiter or anything a
//! provider said. That is the whole point: a model cannot talk itself into a public conversation,
//! and a user cannot be told a conversation is private when it is not.
//!
//! Two rules follow from the state, and both are enforced before anything is sent:
//!
//! * **Local inference.** A private conversation is answered by a model whose weights are on this
//!   machine. If none is available the turn fails and says so; it never falls back to a remote
//!   provider.
//! * **No external tool.** A configured MCP tool receives model-generated arguments and may send
//!   them to a server, so a private conversation withdraws those. The application's own read-only
//!   tools have closed argument sets and disclose nothing private, so they stay.
//!
//! The way out is explicit. [`Model::chat_request_public_context`] shows exactly what would have
//! been disclosed, and [`Model::chat_make_public`] then starts a **clean public conversation**.
//! Nothing is redacted automatically: sanitising prose is not a guarantee, so the safe offer is to
//! leave the private conversation behind rather than send a cleaned version of it.

use super::{CommandOutcome, Model};
use crate::model::chat::Speaker;
use std::collections::BTreeSet;

/// What kind of local evidence made a conversation private.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum PrivateEvidence {
    /// A selected local original was read for the model.
    LocalFile,
    /// The owner approved sharing a project folder with a named local provider.
    ProjectFolder,
    /// Clipboard text was imported into the draft and sent.
    Clipboard,
}

impl PrivateEvidence {
    /// The localisation key naming this evidence.
    pub fn key(self) -> &'static str {
        match self {
            PrivateEvidence::LocalFile => "ai.privacy.evidence.local_file",
            PrivateEvidence::ProjectFolder => "ai.privacy.evidence.project_folder",
            PrivateEvidence::Clipboard => "ai.privacy.evidence.clipboard",
        }
    }

    /// Every kind, in report order.
    pub const ALL: [PrivateEvidence; 3] = [
        PrivateEvidence::LocalFile,
        PrivateEvidence::ProjectFolder,
        PrivateEvidence::Clipboard,
    ];
}

/// The privacy of one conversation. Empty means public.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ConversationPrivacy {
    evidence: BTreeSet<PrivateEvidence>,
}

impl ConversationPrivacy {
    /// True when local evidence is part of this conversation.
    pub fn is_private(&self) -> bool {
        !self.evidence.is_empty()
    }

    /// The evidence present, in a stable order.
    pub fn evidence(&self) -> impl Iterator<Item = PrivateEvidence> + '_ {
        self.evidence.iter().copied()
    }

    /// Record that local evidence entered the conversation.
    pub fn note(&mut self, evidence: PrivateEvidence) {
        self.evidence.insert(evidence);
    }

    /// Return to a public conversation. Only a successful new conversation may do this.
    pub fn make_public(&mut self) {
        self.evidence.clear();
    }
}

/// What a transfer of this conversation to a remote provider would disclose.
///
/// It is deliberately *local*: the samples exist so the owner can recognise what is being withheld,
/// and they are never sent anywhere themselves.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DisclosurePreview {
    /// The evidence present in the conversation.
    pub evidence: Vec<PrivateEvidence>,
    /// Lines withheld from any remote request.
    pub withheld: usize,
    /// Lines that are not private and would be shareable in a public conversation.
    pub shareable: usize,
    /// Bounded, local-only samples of the withheld text.
    pub samples: Vec<String>,
}

impl DisclosurePreview {
    /// The longest sample kept per withheld line.
    const SAMPLE_CHARS: usize = 160;
    /// The most samples kept.
    const MAX_SAMPLES: usize = 4;
}

impl Model {
    /// The privacy of the current conversation.
    pub fn chat_privacy(&self) -> &ConversationPrivacy {
        &self.chat_session.privacy
    }

    /// True when this conversation holds local evidence.
    pub fn chat_is_private(&self) -> bool {
        self.chat_session.privacy.is_private()
    }

    /// What a remote transfer would disclose, or `None` for a public conversation.
    ///
    /// This is a local read: it never contacts a provider and never writes the transcript.
    pub fn chat_disclosure_preview(&self) -> Option<DisclosurePreview> {
        if !self.chat_is_private() {
            return None;
        }
        let mut withheld = 0usize;
        let mut shareable = 0usize;
        let mut samples = Vec::new();
        for line in &self.chat_session.lines {
            if line.is_withheld() {
                withheld += 1;
                if samples.len() < DisclosurePreview::MAX_SAMPLES {
                    let sample: String = line
                        .text
                        .split_whitespace()
                        .collect::<Vec<_>>()
                        .join(" ")
                        .chars()
                        .take(DisclosurePreview::SAMPLE_CHARS)
                        .collect();
                    if !sample.is_empty() {
                        samples.push(format!("{}: {sample}", self.speaker_label(line.speaker)));
                    }
                }
            } else {
                shareable += 1;
            }
        }
        Some(DisclosurePreview {
            evidence: self.chat_session.privacy.evidence().collect(),
            withheld,
            shareable,
            samples,
        })
    }

    /// The localized speaker name for a line, used in a review message.
    fn speaker_label(&self, speaker: Speaker) -> String {
        self.t(speaker.label_key())
    }

    /// Ask the owner to review what leaving this conversation public would mean.
    ///
    /// The dialog is the ordinary confirmation dialog, so the transition needs a deliberate
    /// answer. Nothing changes until [`Model::chat_make_public`] runs.
    pub fn chat_request_public_context(&mut self) -> CommandOutcome {
        let Some(preview) = self.chat_disclosure_preview() else {
            return CommandOutcome::None;
        };
        let mut message = self.t("ai.privacy.preview.intro");
        let evidence: Vec<String> = preview
            .evidence
            .iter()
            .map(|evidence| self.t(evidence.key()))
            .collect();
        message.push('\n');
        message.push_str(&self.tf(
            "ai.privacy.preview.evidence",
            &[("evidence", &evidence.join(", "))],
        ));
        message.push('\n');
        message.push_str(&self.tf(
            "ai.privacy.preview.counts",
            &[
                ("withheld", &preview.withheld.to_string()),
                ("shareable", &preview.shareable.to_string()),
            ],
        ));
        if !preview.samples.is_empty() {
            message.push('\n');
            message.push_str(&self.t("ai.privacy.preview.samples"));
            for sample in &preview.samples {
                message.push_str("\n• ");
                message.push_str(sample);
            }
        }
        message.push('\n');
        message.push_str(&self.t("ai.privacy.preview.outcome"));
        self.open_dialog(super::Dialog::Confirm {
            title_key: "ai.privacy.confirm_title".to_string(),
            message,
            action: super::dialogs::ConfirmAction::MakeChatPublic,
        });
        CommandOutcome::Ok
    }

    /// Start a clean public conversation after the owner reviewed the transfer.
    ///
    /// The private transcript is left behind rather than cleaned: a public conversation with no
    /// private material in it is the only thing that can be promised. Refuses while an answer is
    /// running, so a reviewed decision cannot race a worker.
    pub fn chat_make_public(&mut self) -> CommandOutcome {
        if self.chat_is_running() {
            let message = self.t("ai.chat.busy");
            self.report_error(&message);
            return CommandOutcome::Failed(message);
        }
        self.cancel_chat_job();
        self.clear_conversation();
        let message = self.t("ai.privacy.public_started");
        self.report_done(message, None);
        CommandOutcome::Ok
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::chat::Speaker;

    /// The state is application-owned: nothing a model says or a delimiter shows can change it.
    #[test]
    fn privacy_state_is_recorded_by_the_application_and_only_cleared_deliberately() {
        let mut privacy = ConversationPrivacy::default();
        assert!(!privacy.is_private());
        assert_eq!(privacy.evidence().count(), 0);
        privacy.note(PrivateEvidence::Clipboard);
        assert!(privacy.is_private());
        assert_eq!(
            privacy.evidence().collect::<Vec<_>>(),
            vec![PrivateEvidence::Clipboard]
        );
        privacy.note(PrivateEvidence::LocalFile);
        assert_eq!(
            privacy.evidence().collect::<Vec<_>>(),
            vec![PrivateEvidence::LocalFile, PrivateEvidence::Clipboard],
            "a stable report order"
        );
        // Recording the same evidence twice is not an error and does not duplicate it.
        privacy.note(PrivateEvidence::Clipboard);
        assert_eq!(privacy.evidence().count(), 2);
        privacy.make_public();
        assert!(!privacy.is_private());
        assert_eq!(privacy.evidence().count(), 0);
    }

    /// The evidence keys are real localisation keys, not display strings.
    #[test]
    fn every_evidence_kind_has_a_localisation_key() {
        for evidence in PrivateEvidence::ALL {
            assert!(evidence.key().starts_with("ai.privacy.evidence."));
        }
        let _ = Speaker::User;
    }
}
