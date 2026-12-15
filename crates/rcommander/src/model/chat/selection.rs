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
        // A remote binding is offered only when the owner selected it explicitly and remote model
        // use is enabled. Automatic routing may pick a remote model for an ordinary question, but
        // that is not the owner pointing a project at a provider, and it must not become a folder
        // grant by itself.
        if self.chat_session.remote_model_selected && !self.settings.agent.allow_remote_models {
            return None;
        }
        let remote_selected = self.chat_session.remote_model_selected;
        let manual =
            self.chat_preference(remote_selected)
                .and_then(|preference| match preference {
                    ChatPreference::Manual { id, binding, .. } => Some((id, binding)),
                    ChatPreference::Automatic => None,
                });
        if let Some((id, expected)) = manual
            && expected.connection().is_some()
        {
            let resolved = rc_core::providers::resolve(&self.effective_catalogue(), id).ok()?;
            let on_device = resolved.local && super::generation::is_loopback(&resolved);
            let matches = GenerationBinding::routed(&resolved) == *expected;
            let eligible = if remote_selected {
                matches && !on_device
            } else {
                matches && on_device
            };
            return eligible.then(|| Pin::routed(&resolved, false));
        }
        if remote_selected {
            // An Automatic remote preference names no reviewable provider.
            return None;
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

    /// True when this project pin names a model that is not running on this machine.
    ///
    /// A direct legacy pin is only offered for an on-device provider, so it is always local.
    pub(in crate::model) fn project_pin_is_remote(&self, pin: &Pin) -> bool {
        match pin {
            Pin::Routed { id, .. } => rc_core::providers::resolve(&self.effective_catalogue(), id)
                .is_ok_and(|model| !(model.local && super::generation::is_loopback(&model))),
            Pin::Direct(_) => false,
        }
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
        if remote && let Some(project_pin) = self.chat_session.project_pin.clone() {
            if !self.settings.agent.allow_remote_models {
                let message = self.t("dev.scope.remote_disabled");
                self.report_error(&message);
                return Err(CommandOutcome::Failed(message));
            }
            // The project's own review already covered this destination. Reusing it is not a new
            // remote consent: the gate below still refuses when the run is missing or stale.
            if self
                .chat_session
                .project_remote
                .as_ref()
                .is_some_and(|run| self.project_remote_current(&project_pin, run))
            {
                // The project stays on the model it was granted to. If the composer now names a
                // different remote binding, that is a new destination and needs a new review.
                let selected = self.preference_pin(true)?;
                if selected
                    .as_ref()
                    .is_none_or(|selected| !project_pin.same_target(selected))
                {
                    return Err(self.project_provider_changed());
                }
                return Ok(TurnSelection {
                    pin: Some(project_pin),
                    local_only: false,
                    ..Default::default()
                });
            }
            if let Some(run) = self.chat_session.project_remote.take() {
                run.access.revoke();
            }
            let message = self.t("dev.scope.remote_review_required");
            self.report_error(&message);
            return Err(CommandOutcome::Failed(message));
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
