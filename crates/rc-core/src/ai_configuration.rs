//! Compatibility for AI settings written before model routing.
//!
//! Migration is deterministic and never discovers a provider, changes an authorization
//! decision, or writes settings. The caller can persist the resulting catalogue normally.

use crate::config::Agent;
use crate::model_catalog::{Capability, ModelCatalog};
use crate::providers::{ProviderConnection, normalize_base_url};
use crate::routing::{chat_catalogue_with_fallback, is_local_chat_candidate};
use serde::{Deserialize, Serialize};

/// The chat default can follow the existing route or name an exact provider binding.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum ChatPreference {
    Automatic,
    Manual {
        id: String,
        binding: crate::generation::GenerationBinding,
        fallback: bool,
    },
}

fn legacy_connection(agent: &Agent) -> Option<ProviderConnection> {
    if agent.model.trim().is_empty() || agent.provider_url.trim().is_empty() {
        return None;
    }
    ModelCatalog::with_legacy_connection(&agent.provider_kind, &agent.provider_url)
        .ok()?
        .connections
        .into_iter()
        .next()
        .filter(ProviderConnection::looks_local)
}

/// Project a legacy catalogue onto its already selected local server.
///
/// A pre-registry profile identifies one connection and explicitly marks the selected text model
/// local and enabled. Keep that connection ID, the model records, and existing route order.
/// Profiles without that evidence keep their old format and execution path.
pub fn migrate_legacy_catalogue(agent: &Agent) -> Option<ModelCatalog> {
    let saved = &agent.model_catalog;
    if !saved.connections.is_empty() {
        return None;
    }
    let mut connection = legacy_connection(agent)?;
    let selected = saved.models.iter().find(|model| {
        connection
            .kind
            .matches_model_id(&model.model_id, agent.model.trim())
            && model.enabled
            && model.effective_capabilities().contains(&Capability::Text)
            // A legacy profile migrates when its selected model is established on-device. The old
            // handwritten flag is no longer required, so an upgraded profile does not have to be
            // repaired by hand before it works. The connection does not exist in the catalogue yet —
            // building it is what this function does — so the evidence comes from the legacy endpoint.
            && crate::locality::classify(&crate::locality::Facts {
                kind: connection.kind,
                base_url: &connection.base_url,
                provider_model: &model.model_id,
                owner: crate::locality::owner_statement(model.local, model.locality_override),
                runtime: None,
            })
            .locality
            .is_on_device()
    })?;
    if saved
        .models
        .iter()
        .any(|model| model.connection_id != selected.connection_id)
    {
        return None;
    }
    connection.id.clone_from(&selected.connection_id);
    let mut migrated = saved.clone();
    migrated.connections.push(connection);
    migrated.validate().ok()?;
    Some(chat_catalogue_with_fallback(&migrated, Some(&selected.id)))
}

/// Whether Chat uses the metered router. Unrelated advanced settings do not
/// displace a previously selected loopback model.
pub fn uses_routed_chat(agent: &Agent) -> bool {
    let catalog = &agent.model_catalog;
    if catalog.connections.is_empty() {
        return false;
    }
    if matches!(&agent.chat_model, Some(ChatPreference::Automatic))
        || matches!(
            &agent.chat_model,
            Some(ChatPreference::Manual { binding, .. }) if binding.connection().is_some()
        )
    {
        return true;
    }
    let Some(legacy) = legacy_connection(agent) else {
        return true;
    };
    if catalog.routes.iter().any(|route| {
        matches!(route.task.as_str(), "chat" | "default") && !route.model_ids.is_empty()
    }) {
        return true;
    }
    // A disabled connection or an existing binding for the prior model is authoritative,
    // even when it cannot serve the Chat workload. The legacy path must not bypass it.
    catalogue_controls_legacy_model(catalog, &legacy, agent.model.trim())
}

/// Official service defaults from https://api-docs.deepseek.com/api/list-models/
/// (2026-12-22). Custom deployments require their own measurements.
pub fn deepseek_defaults(binding: &crate::generation::GenerationBinding) -> Option<(u64, u64)> {
    let endpoint = binding.endpoint().trim_end_matches('/');
    let origin = endpoint.strip_suffix("/v1").unwrap_or(endpoint);
    let official = origin.eq_ignore_ascii_case("https://api.deepseek.com")
        || origin.eq_ignore_ascii_case("https://api.deepseek.com:443");
    (binding.provider() == "deepseek" && official).then_some((1_048_576, 393_216))
}

/// Remote context comes from the service. Unknown windows still need a user choice.
pub fn remote_chat_window(
    catalog: &ModelCatalog,
    model: &crate::model_catalog::ModelProfile,
) -> Option<u64> {
    let locality = crate::providers::model_locality(catalog, model).locality;
    if !locality.leaves_this_computer() {
        return None;
    }
    let checked = model.probed.as_ref().and_then(|p| p.effective_context);
    model
        .reported_context_tokens()
        .into_iter()
        .chain(checked)
        .min()
        .or_else(|| {
            let resolved = crate::providers::resolve(catalog, &model.id).ok()?;
            let binding = crate::generation::GenerationBinding::routed(&resolved);
            deepseek_defaults(&binding).map(|(window, _)| window)
        })
}

/// Effective Chat preferences for a profile or its advanced options draft.
pub fn effective_chat_catalogue(agent: &Agent, catalog: &ModelCatalog) -> ModelCatalog {
    let preferred = legacy_connection(agent).and_then(|legacy| {
        catalog.models.iter().find(|model| {
            legacy
                .kind
                .matches_model_id(&model.model_id, agent.model.trim())
                && is_local_chat_candidate(catalog, model)
                && catalog.connections.iter().any(|connection| {
                    connection.id == model.connection_id && same_endpoint(connection, &legacy)
                })
        })
    });
    let preferred_id = preferred.map(|model| model.id.as_str());
    let mut chat = chat_catalogue_with_fallback(catalog, preferred_id);
    for model in &mut chat.models {
        if let Some(window) = remote_chat_window(catalog, model) {
            model.context_tokens = None;
            model.provider_context_tokens = Some(window);
        }
    }
    chat
}

/// Whether the legacy connection must honour a catalogue entry or an explicitly disabled endpoint.
pub fn catalogue_controls_legacy_model(
    catalog: &ModelCatalog,
    provider: &ProviderConnection,
    name: &str,
) -> bool {
    catalog.connections.iter().any(|connection| {
        same_endpoint(connection, provider)
            && (!connection.enabled
                || catalog.models.iter().any(|model| {
                    model.connection_id == connection.id
                        && connection.kind.matches_model_id(&model.model_id, name)
                }))
    })
}

fn same_endpoint(connection: &ProviderConnection, legacy: &ProviderConnection) -> bool {
    connection.kind == legacy.kind
        && normalize_base_url(&connection.base_url).ok()
            == normalize_base_url(&legacy.base_url).ok()
}
