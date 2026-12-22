//! Explicit, one-turn transfer of authorized text. The normal send path keeps its own scope.
use super::{Model, generation};
use rc_core::generation::{GenerationBinding, GenerationTask};
use rc_core::model_catalog::Capability;
use rc_runtime::project_transfer::{live::TransferSession, *};

pub(crate) struct Pending {
    pub session: TransferSession,
    pub window: u64,
    pub output: u64,
    pub binding: GenerationBinding,
}

pub(crate) struct Transcript {
    pub conversation: String,
    pub participant: String,
    pub entries: Vec<SourceEntry>,
    pub system: String,
    pub input: String,
    pub binding: GenerationBinding,
    pub account: String,
}

impl Transcript {
    pub fn build(self, model: &Model) -> Result<TransferRequest, String> {
        let binding = self.binding;
        let profile = generation::catalogue_model(model, &binding)
            .filter(|m| m.enabled)
            .ok_or_else(|| model.t("ai.remote.scope_changed"))?;
        let plan = generation::plan_for_binding(model, binding.clone(), GenerationTask::Chat);
        let window = plan.working_context_limit().map(|limit| limit.0);
        let reasoning = plan.requested_reasoning();
        let ceiling = profile
            .max_output_tokens
            .or_else(|| generation::deepseek_defaults(&binding).map(|p| p.1));
        let output = plan
            .requested_output()
            .unwrap_or_else(|| {
                if let Some((_, cap)) = generation::deepseek_defaults(&binding) {
                    cap
                } else {
                    generation::chat_default_output(&profile, window, 1024)
                }
            })
            .min(ceiling.unwrap_or(u64::MAX));
        let revision = self.entries.last().map_or(0, |item| item.entry.revision);
        let task = format!("text-{}-{revision}", self.participant);
        let inventory = build_inventory(
            InventoryRequest {
                revision,
                conversation_id: self.conversation.clone(),
                task_id: task.clone(),
                source_participant: self.participant.clone(),
                source_model: String::new(),
                source_account: String::new(),
                destination_participant: self.participant.clone(),
                destination_account: self.account.clone(),
                language: model.settings.language.clone(),
                reasoning,
                required_tools: vec![],
                source_compressed_view: false,
                workspace: None,
            },
            self.entries,
        );
        let mut request = TransferRequest {
            inventory,
            destination: TransferDestination {
                conversation_id: self.conversation,
                task_id: task,
                participant: self.participant,
                delegated_from: None,
                account: self.account,
                endpoint: binding.endpoint().into(),
                provider: binding.provider().into(),
                model: binding.name().into(),
                local: false,
                language_supported: true,
                reasoning_supported: profile
                    .effective_capabilities()
                    .contains(&Capability::Reasoning),
                tools: vec![],
                context_window: window,
                disclosure: TransferDisclosure::FullProjectHistory,
                cost: TransferCost::Unknown,
                budget_remaining: None,
            },
            system_instructions: self.system,
            active_turn: Some(self.input),
            tool_specs: vec![],
            output_reserve_tokens: output,
            reasoning_reserve_tokens: if reasoning { output } else { 0 },
        };
        let full = decide_transfer(&request)
            .preview
            .projected_outgoing_tokens
            .saturating_sub(output);
        request.destination.cost = profile
            .prices_at(chrono::Utc::now().timestamp())
            .estimate(full, 0, output)
            .map_or(TransferCost::Unknown, TransferCost::Known);
        Ok(request)
    }
}

pub(crate) fn preview(
    model: &Model,
    request: &TransferRequest,
) -> Result<(String, String), String> {
    let record = prepare_transfer(request).record;
    if let Some(reason) = record.pause_reason() {
        return Err(format!(
            "{} · {}",
            model.t("transfer.paused"),
            model.t(reason.code())
        ));
    }
    if let FitDecision::ReducedContextWithLookup {
        shortfall_tokens, ..
    } = &record.decision
    {
        return Err(model.tf(
            "transfer.shortfall",
            &[("tokens", &shortfall_tokens.to_string())],
        ));
    }
    let p = &record.preview;
    let summary = model.tf(
        "transfer.preview",
        &[
            (
                "target",
                &format!(
                    "{} / {} · {} · {} · {}",
                    p.destination_provider,
                    p.destination_model,
                    p.destination_endpoint,
                    p.destination_account,
                    p.destination_participant
                ),
            ),
            ("mode", &model.t(record.mode().unwrap().code())),
            ("history", &p.stored_history_tokens.to_string()),
            ("total", &p.projected_outgoing_tokens.to_string()),
            (
                "window",
                &p.working_context_tokens.unwrap_or_default().to_string(),
            ),
            ("output", &p.reserved_output_tokens.to_string()),
            ("omitted", &p.omissions.len().to_string()),
            (
                "cost",
                &match p.estimated_cost {
                    TransferCost::Known(n) => n.to_string(),
                    TransferCost::Free => "0".into(),
                    TransferCost::Unknown => "?".into(),
                },
            ),
        ],
    );
    Ok((record.digest, summary))
}

pub(crate) fn confirm(
    model: &Model,
    request: &TransferRequest,
    digest: &str,
    binding: GenerationBinding,
) -> Result<Pending, String> {
    let prepared = prepare_transfer(request);
    if prepared.record.digest != digest || prepared.record.mode() != Some(TransferMode::FullHistory)
    {
        return Err(model.t("ai.remote.scope_changed"));
    }
    let now = chrono::Utc::now().timestamp();
    let consent = prepared.approve_manual(now).map_err(|e| format!("{e:?}"))?;
    let session =
        TransferSession::open(&model.config_dir(), request, &prepared, &consent, &[], now)?;
    Ok(Pending {
        session,
        window: request.destination.context_window.unwrap_or_default(),
        output: request.output_reserve_tokens,
        binding,
    })
}

impl Model {
    pub(crate) fn transfer_recovery(&self, room: bool) -> Result<Option<(String, String)>, String> {
        let id = self.transfer_conversation(room)?;
        let receipt = TransferSession::uncertain(&self.config_dir(), id)?;
        Ok(receipt.map(|r| {
            let target = format!(
                "{} · {} · {}",
                r.destination_model, r.destination_account, r.destination_endpoint
            );
            let summary = self.tf("transfer.uncertain", &[("target", &target)]);
            (r.preview_digest, summary)
        }))
    }

    fn transfer_conversation(&self, room: bool) -> Result<&str, String> {
        if room {
            self.room()
                .map(|r| r.id.as_str())
                .ok_or_else(|| self.t("room.not_open"))
        } else {
            Ok(&self.chat_session.conversation_id)
        }
    }

    pub(crate) fn abandon_transfer(&self, room: bool, digest: &str) -> Result<(), String> {
        TransferSession::reconcile(
            &self.config_dir(),
            self.transfer_conversation(room)?,
            digest,
            false,
            chrono::Utc::now().timestamp(),
        )
    }
}
