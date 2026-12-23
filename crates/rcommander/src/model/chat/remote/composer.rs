//! Resolve and review the exact destination chosen in the chat composer.

use super::{
    CommandOutcome, ComposerReview, Model, Pin, Review, Side, Target, WorkspaceReview,
    context_refused,
};

impl Model {
    pub(in crate::model::chat) fn next_remote_target(
        &mut self,
        input: &str,
        pin: Option<&Pin>,
    ) -> Result<Target, CommandOutcome> {
        let selected = match pin {
            Some(Pin::Routed { id, .. }) => self.disclosure_target(Some(id), ""),
            Some(Pin::Direct(binding)) => self.scoped_legacy_target(binding.name(), Some(binding)),
            None if self.routing_enabled() => {
                let mut catalogue = self.effective_catalogue();
                let local_ids: Vec<_> = catalogue
                    .models
                    .iter()
                    .filter(|model| {
                        rc_core::providers::model_locality(&catalogue, model)
                            .locality
                            .is_on_device()
                    })
                    .map(|model| model.id.clone())
                    .collect();
                for model in &mut catalogue.models {
                    if local_ids.contains(&model.id) {
                        model.enabled = false;
                    }
                }
                let workspace = self.workspace().filter(|_| {
                    !self.chat_session.context_free && !self.chat_session.read_original
                });
                let workspace_turn = workspace.is_some();
                let prompt = if let Some(workspace) = workspace
                    && !self.chat_session.workspace_editing
                {
                    self.workspace_review_prompt(workspace, input)
                        .map_err(|message| self.disclosure_failed(message))?
                } else {
                    None
                };
                let original =
                    self.chat_session.read_original || (workspace_turn && prompt.is_none());
                let mut decision =
                    self.review_admission(&catalogue, input, prompt.as_deref(), original, None)?;
                if prompt.is_some() && context_refused(&decision) {
                    decision = self.review_admission(&catalogue, input, None, true, None)?;
                }
                let Some(id) = decision.model_id() else {
                    return Err(self.disclosure_failed(self.routing_decision_message(&decision)));
                };
                self.disclosure_target(Some(id), "")
            }
            None => self.scoped_legacy_target(&self.settings.agent.model, None),
        };
        selected.map_err(|key| self.disclosure_failed(self.t(key)))
    }

    fn review_admission(
        &mut self,
        catalogue: &rc_core::model_catalog::ModelCatalog,
        input: &str,
        workspace_prompt: Option<&str>,
        original: bool,
        pin: Option<&Pin>,
    ) -> Result<rc_core::routing::Decision, CommandOutcome> {
        let messages = [
            rc_llm::Message::system(super::super::chat_system_instruction(
                "",
                original || workspace_prompt.is_some(),
                workspace_prompt.is_some(),
            )),
            rc_llm::Message::user(workspace_prompt.unwrap_or(input)),
        ];
        let tokens = if workspace_prompt.is_some() {
            rc_runtime::chat_context::framed_prompt_tokens(&messages)
        } else {
            super::super::estimate_prompt_tokens(&messages)
        };
        let mut work = super::super::routed_chat_workload(tokens, original, original, true);
        let ledger = self
            .load_quota_ledger()
            .map_err(|message| self.disclosure_failed(message))?;
        self.choose_routed_chat(catalogue, &ledger, &mut work, original, true, pin)
            .map_err(|message| self.disclosure_failed(message))
    }

    pub(super) fn scoped_legacy_target(
        &self,
        model: &str,
        binding: Option<&rc_core::generation::GenerationBinding>,
    ) -> Result<Target, &'static str> {
        let target = self.disclosure_target(None, model)?;
        let matches = binding.is_none_or(|binding| {
            rc_core::generation::GenerationBinding::new(
                None,
                target.connection.kind.label(),
                &target.connection.base_url,
                model,
            )
            .as_ref()
                == Ok(binding)
        });
        let authoritative = rc_core::ai_configuration::catalogue_controls_legacy_model(
            &self.effective_catalogue(),
            &target.connection,
            model,
        );
        if !matches || authoritative {
            return Err("ai.chat.binding_unavailable");
        }
        let locality = rc_core::locality::classify(&rc_core::locality::Facts {
            kind: target.connection.kind,
            base_url: &target.connection.base_url,
            provider_model: model,
            owner: None,
            runtime: None,
        });
        if locality.locality.is_on_device() {
            return Err("ai.chat.binding_unavailable");
        }
        Ok(target)
    }

    pub(in crate::model::chat) fn prepare_task_review(
        &mut self,
        target: Target,
        input: String,
        placement: Option<Side>,
    ) -> CommandOutcome {
        if self.chat_session.has_clipboard_draft() {
            return self.disclosure_failed(self.t("ai.chat.clipboard.local_only"));
        }
        if !self.remote_target_current(&target) {
            return self.remote_scope_error();
        }
        if let Err(error) = self.egress_broker().check_inference(&target.destination) {
            return self.disclosure_failed(self.tf(
                "ai.chat.remote_forbidden",
                &[("reason", &error.to_string())],
            ));
        }
        let composer = Some(ComposerReview { placement });
        if let Some(workspace) = self
            .workspace()
            .filter(|_| !self.chat_session.context_free && !self.chat_session.read_original)
            .cloned()
        {
            let edits = self.chat_session.workspace_editing;
            let prompt = if edits {
                None
            } else {
                match self.workspace_review_prompt(&workspace, &input) {
                    Ok(prompt) => prompt,
                    Err(message) => return self.disclosure_failed(message),
                }
            };
            if let Some(prompt) = prompt {
                if let Some(resolved) = &target.resolved {
                    let catalogue = self.effective_catalogue();
                    let pin = Pin::routed(resolved, false);
                    let decision = match self.review_admission(
                        &catalogue,
                        &input,
                        Some(&prompt),
                        false,
                        Some(&pin),
                    ) {
                        Ok(decision) => decision,
                        Err(outcome) => return outcome,
                    };
                    if context_refused(&decision) {
                        return self.prepare_range_review(target, &input, false, false, composer);
                    }
                    if decision.model_id().is_none() {
                        return self.disclosure_failed(self.routing_decision_message(&decision));
                    }
                }
                self.chat_session.pending_remote = Some(Review {
                    target,
                    input,
                    sources: Vec::new(),
                    workspace: Some((workspace, WorkspaceReview::Complete(prompt))),
                    composer,
                    include_history: false,
                    history_digest: 0,
                    history_messages: 0,
                    history_tokens: 0,
                });
                return CommandOutcome::Ok;
            }
            return self.prepare_range_review(target, &input, false, edits, composer);
        }
        let sources = self.chat_session.sources.active_ids();
        if self.chat_session.read_original && !self.remote_originals_current() {
            return self.remote_scope_error();
        }
        if let Some(resolved) = target.resolved.as_ref() {
            let catalogue = self.effective_catalogue();
            let pin = Pin::routed(resolved, false);
            match self.review_admission(
                &catalogue,
                &input,
                None,
                self.chat_session.read_original,
                Some(&pin),
            ) {
                Ok(decision) if decision.model_id().is_none() => {
                    return self.disclosure_failed(self.routing_decision_message(&decision));
                }
                Err(outcome) => return outcome,
                _ => {}
            }
        }
        let text_only = !self.chat_session.read_original;
        let include_history = !text_only && !sources.is_empty();
        let (history_digest, history_messages, history_tokens) = if include_history {
            self.remote_history_snapshot()
        } else {
            (0, 0, 0)
        };
        self.chat_session.pending_remote = Some(Review {
            target,
            input,
            sources: if text_only { Vec::new() } else { sources },
            workspace: None,
            composer,
            include_history,
            history_digest,
            history_messages,
            history_tokens,
        });
        if text_only && self.settings.agent.allow_remote_models {
            // The profile already authorizes ordinary remote chat. The broker still limits
            // each new request to its typed question and exact destination.
            return self.chat_confirm_remote_review();
        }
        CommandOutcome::Ok
    }
}
