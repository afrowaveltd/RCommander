//! Capture the composer decision before any disclosure or source review can pause it.

use super::{CommandOutcome, Model, Pin, remote};
use rc_core::ai_configuration::ChatPreference;
use rc_core::generation::GenerationBinding;

#[derive(Clone, Default)]
pub(super) struct TurnSelection {
    pub pin: Option<Pin>,
    pub local_only: bool,
    pub review: Option<Box<remote::Target>>,
}

impl Model {
    pub(in crate::model) fn developer_provider_pin(&self) -> Option<Pin> {
        if self.chat_session.remote_model_selected {
            return None;
        }
        let manual = self
            .chat_preference(false)
            .and_then(|preference| match preference {
                ChatPreference::Manual { id, binding, .. } => Some((id, binding)),
                ChatPreference::Automatic => None,
            });
        if let Some((id, expected)) = manual
            && expected.connection().is_some()
        {
            let resolved = rc_core::providers::resolve(&self.effective_catalogue(), id).ok()?;
            return (resolved.local
                && super::generation::is_loopback(&resolved)
                && GenerationBinding::routed(&resolved) == *expected)
                .then(|| Pin::routed(&resolved, false));
        }
        if manual.is_none() && self.routing_enabled() {
            return self
                .chat_generation_models()
                .into_iter()
                .find(|model| model.local && super::generation::is_loopback(model))
                .map(|model| Pin::routed(&model, false));
        }
        let provider = self.ai_provider()?;
        let name = manual
            .map(|(_, binding)| binding.name())
            .or_else(|| self.ai_model())?;
        let binding = super::generation::direct_binding(provider.as_ref(), name)?;
        (manual.is_none_or(|(_, expected)| *expected == binding)
            && super::generation::direct_locality(provider.as_ref(), name).is_on_device()
            && self.legacy_chat_binding_current(&binding))
        .then_some(Pin::Direct(binding))
    }

    pub(super) fn legacy_chat_binding_current(&self, binding: &GenerationBinding) -> bool {
        let Some(provider) = self.ai_provider() else {
            return false;
        };
        let Some(kind) = rc_core::providers::ProviderKind::parse(provider.kind()) else {
            return false;
        };
        let connection = rc_core::providers::ProviderConnection {
            kind,
            ..rc_core::providers::ProviderConnection::new("default", provider.base_url())
        };
        super::generation::direct_binding(provider.as_ref(), binding.name()).as_ref()
            == Some(binding)
            && !rc_core::ai_configuration::catalogue_controls_legacy_model(
                &self.effective_catalogue(),
                &connection,
                binding.name(),
            )
    }

    pub(super) fn composer_selection(
        &mut self,
        input: &str,
    ) -> Result<TurnSelection, CommandOutcome> {
        let remote = self.chat_session.remote_model_selected;
        if remote && self.chat_session.project_pin.is_some() {
            return Err(self.project_provider_changed());
        }
        let pin = self.preference_pin(remote)?;
        if remote {
            let target = self.next_remote_target(input, pin.as_ref())?;
            Ok(TurnSelection {
                review: Some(Box::new(target)),
                ..Default::default()
            })
        } else {
            Ok(TurnSelection {
                pin,
                local_only: true,
                ..Default::default()
            })
        }
    }

    /// Check the saved identity before using it. Reusing an ID cannot retarget it.
    fn preference_pin(&mut self, remote: bool) -> Result<Option<Pin>, CommandOutcome> {
        let Some(ChatPreference::Manual {
            id,
            binding,
            fallback,
        }) = self.chat_preference(remote).cloned()
        else {
            return Ok(None);
        };
        if binding.connection().is_none() {
            return Ok(Some(Pin::Direct(binding)));
        }
        let matches =
            rc_core::providers::resolve(&self.effective_catalogue(), &id).is_ok_and(|resolved| {
                GenerationBinding::routed(&resolved) == binding && resolved.local != remote
            });
        if !matches {
            return Err(self.chat_binding_unavailable());
        }
        Ok(Some(Pin::Routed {
            id,
            binding,
            fallback,
        }))
    }
}
