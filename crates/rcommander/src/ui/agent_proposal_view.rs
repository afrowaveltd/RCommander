//! Shared safe presentation helpers for owner-facing repair proposal review (Milestone 2D.2).
//!
//! The Setup Guide assistant cards and Options → Security review surface read the same
//! runtime-held typed proposals and must present them consistently. These helpers contain no
//! state: they only format typed values safely and map stable problem/state codes to localized
//! descriptions without ever revealing credentials.

use crate::model::Model;
use rc_runtime::agent_provider_tools::{AgentProposalState, ProposalProblem};
use rc_runtime::configuration::ConfigValue;

/// URL credentials, query strings and fragments are never shown in the proposal review UI.
pub(crate) fn mask_sensitive_text(text: &str) -> String {
    text.split_whitespace()
        .map(|token| match token.find("://") {
            Some(index) => {
                let mut scheme_start = index;
                for (position, character) in token[..index].char_indices().rev() {
                    if character.is_ascii_alphanumeric() || matches!(character, '+' | '-' | '.') {
                        scheme_start = position;
                    } else {
                        break;
                    }
                }
                let url = &token[scheme_start..];
                let scheme_end = url.find("://").map(|index| index + 3).unwrap_or(0);
                let scheme = &url[..scheme_end];
                let rest = &url[scheme_end..];
                let rest = rest.split(['?', '#']).next().unwrap_or(rest);
                let (authority, path) = match rest.find('/') {
                    Some(index) => (&rest[..index], &rest[index..]),
                    None => (rest, ""),
                };
                let host = authority.rsplit('@').next().unwrap_or(authority);
                format!("{}{}{}{}", &token[..scheme_start], scheme, host, path)
            }
            None => token.to_string(),
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Safe display of a typed configuration value. Secrets are only shown as configured/missing.
pub(crate) fn config_value_display(model: &Model, value: &ConfigValue) -> String {
    match value {
        ConfigValue::Text { value } | ConfigValue::Choice { value } => mask_sensitive_text(value),
        ConfigValue::Bool { value } => {
            if *value {
                model.t("setup.yes").to_string()
            } else {
                model.t("setup.no").to_string()
            }
        }
        ConfigValue::Number { value } => format!("{value}"),
        ConfigValue::FontStyle { family, size } => match size {
            Some(size) => format!("{family} {size}"),
            None => family.clone(),
        },
        ConfigValue::SecretStatus { configured, .. } => {
            if *configured {
                model.t("agent.proposals.secret.configured").to_string()
            } else {
                model.t("agent.proposals.secret.missing").to_string()
            }
        }
        ConfigValue::ActionOnly => model.t("setup.repair.action_only").to_string(),
    }
}

pub(crate) fn proposal_state_key(state: &AgentProposalState) -> &'static str {
    match state {
        AgentProposalState::Pending => "agent.proposals.state.pending",
        AgentProposalState::Rejected => "agent.proposals.state.rejected",
        AgentProposalState::Applied { .. } => "agent.proposals.state.applied",
        AgentProposalState::Reverted => "agent.proposals.state.reverted",
    }
}

/// Localized explanation for why a proposal is stale or unusable. The stable machine code is
/// shown beside it for experienced administrators.
pub(crate) fn proposal_problem_key(problem: ProposalProblem) -> &'static str {
    match problem {
        ProposalProblem::PermissionRevoked => "setup.assistant.proposal.reason.permission_revoked",
        ProposalProblem::PermissionExpired => "setup.assistant.proposal.reason.permission_expired",
        ProposalProblem::PermissionOutOfScope => {
            "setup.assistant.proposal.reason.permission_out_of_scope"
        }
        ProposalProblem::PermissionChanged => "setup.assistant.proposal.reason.permission_changed",
        ProposalProblem::ConnectionMissing => "setup.assistant.proposal.reason.connection_missing",
        ProposalProblem::ConnectionChanged => "setup.assistant.proposal.reason.connection_changed",
        ProposalProblem::ModelMissing => "setup.assistant.proposal.reason.model_missing",
        ProposalProblem::ModelChanged => "setup.assistant.proposal.reason.model_changed",
        ProposalProblem::CredentialChanged => "setup.assistant.proposal.reason.credential_changed",
        ProposalProblem::ConfigurationChanged => {
            "setup.assistant.proposal.reason.configuration_changed"
        }
        ProposalProblem::ProposalUnknown => "setup.assistant.proposal.reason.proposal_unknown",
        ProposalProblem::ProposalRejected => "setup.assistant.proposal.reason.proposal_rejected",
        ProposalProblem::ProposalAlreadyApplied => {
            "setup.assistant.proposal.reason.proposal_already_applied"
        }
        ProposalProblem::ProposalReverted => "setup.assistant.proposal.reason.proposal_reverted",
        ProposalProblem::ProposalChanged => "setup.assistant.proposal.reason.proposal_changed",
        ProposalProblem::ProposalNotReversible => {
            "setup.assistant.proposal.reason.proposal_not_reversible"
        }
    }
}

pub(crate) fn proposal_problem_text(model: &Model, problem: ProposalProblem) -> String {
    format!(
        "{} ({})",
        model.t(proposal_problem_key(problem)),
        problem.code()
    )
}

pub(crate) fn config_step_label(model: &Model, step_id: &str) -> String {
    match rc_runtime::configuration::find_step(step_id) {
        Some(step) => format!("{} ({step_id})", model.t(step.title_key)),
        None => step_id.to_string(),
    }
}

pub(crate) fn verify_step_label(model: &Model, verify_step: &str) -> String {
    match verify_step {
        "test_connection" => model.t("setup.action.test_connection").to_string(),
        "test_inference" => model.t("setup.action.test_inference").to_string(),
        other => other.to_string(),
    }
}
