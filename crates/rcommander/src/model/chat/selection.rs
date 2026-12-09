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
