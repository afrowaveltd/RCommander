//! Compatibility for AI settings written before model routing.
//!
//! Migration is deterministic and never discovers a provider, changes an authorization
//! decision, or writes settings. The caller can persist the resulting catalogue normally.

use crate::config::Agent;
use crate::model_catalog::{Capability, ModelCatalog};
use crate::providers::{ProviderConnection, normalize_base_url};
use crate::routing::{chat_catalogue_with_fallback, is_local_chat_candidate};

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

fn same_model(first: &str, second: &str) -> bool {
    first.strip_suffix(":latest").unwrap_or(first)
        == second.strip_suffix(":latest").unwrap_or(second)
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
        same_model(&model.model_id, agent.model.trim())
            && model.local
            && model.enabled
            && model.effective_capabilities().contains(&Capability::Text)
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
    let Some(legacy) = legacy_connection(agent) else {
        return true;
    };
    if catalog.routes.iter().any(|route| {
        matches!(route.task.as_str(), "chat" | "default") && !route.model_ids.is_empty()
    }) || catalog
        .models
        .iter()
        .any(|model| is_local_chat_candidate(catalog, model))
    {
        return true;
    }
    // A disabled connection or an existing binding for the prior model is authoritative,
    // even when it cannot serve the Chat workload. The legacy path must not bypass it.
    let legacy_url = normalize_base_url(&legacy.base_url).ok();
    catalog.connections.iter().any(|connection| {
        connection.kind == legacy.kind
            && normalize_base_url(&connection.base_url).ok() == legacy_url
            && (!connection.enabled
                || catalog.models.iter().any(|model| {
                    model.connection_id == connection.id
                        && same_model(&model.model_id, agent.model.trim())
                }))
    })
}
