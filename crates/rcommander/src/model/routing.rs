//! The model registry page and discovery in the model (Phase 16.20).
//!
//! The catalogue is a settings document, so the app edits it in place like every other page of
//! the options dialog. What lives here is the part that is not drawing:
//!
//! * adding, removing and validating a provider connection;
//! * turning the egress switch on and off;
//! * asking one connection what it currently advertises and recording the answer as evidence
//!   (`rc_core::providers::observe`), which never overwrites an owner decision;
//! * a one-line summary of what the catalogue holds, for the page and the status line.
//!
//! Discovery is *not* a silent rewrite: a newly advertised model arrives switched off, a model the
//! server stopped listing is reported rather than deleted, and a profile that cannot be validated
//! is refused before anything is stored.

use super::{CommandOutcome, Model};
use rc_core::providers::{self, ObservedModel, ProviderConnection};
use rc_llm::Provider;
use std::collections::BTreeSet;

/// Whether an installed declarative provider definition can currently be used.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DefinitionAvailability {
    /// Parsed, compatible with a protocol adapter, and not disabled by the owner.
    Available,
    /// Installed but switched off through the existing disabled-plugin list.
    Disabled,
    /// No definition with this id is installed or bundled.
    Missing,
    /// Parsed but its protocol has no adapter in this build.
    Incompatible(String),
}

/// Local wallet presence for one provider connection's API key. It never contains key
/// material: presence, a locked wallet and an unavailable wallet are separate states.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProviderKeyStatus {
    Stored,
    Missing,
    Locked,
    Unavailable,
}

impl ProviderKeyStatus {
    pub fn key(self) -> &'static str {
        match self {
            Self::Stored => "ai.strata.key.stored",
            Self::Missing => "ai.strata.key.missing",
            Self::Locked => "ai.strata.key.locked",
            Self::Unavailable => "ai.strata.key.unavailable",
        }
    }
}

impl Model {
    /// Every configured connection, in the order the page lists them.
    pub fn catalogue_connections(&self) -> &[ProviderConnection] {
        &self.settings.agent.model_catalog.connections
    }

    /// Add a connection to the live catalogue, refusing an id that is already taken.
    pub fn add_catalogue_connection(
        &mut self,
        connection: ProviderConnection,
    ) -> Result<(), String> {
        let mut catalogue = std::mem::take(&mut self.settings.agent.model_catalog);
        let outcome = self.add_connection_to(&mut catalogue, connection);
        self.settings.agent.model_catalog = catalogue;
        match outcome {
            Ok(()) => {
                self.mark_settings_dirty();
                Ok(())
            }
            Err(message) => Err(message),
        }
    }

    /// Add a connection to whichever catalogue the caller holds (the options dialog edits a draft).
    pub fn add_connection_to(
        &self,
        catalogue: &mut rc_core::model_catalog::ModelCatalog,
        connection: ProviderConnection,
    ) -> Result<(), String> {
        if let Err(error) = connection.validate() {
            return Err(error.to_string());
        }
        if catalogue
            .connections
            .iter()
            .any(|existing| existing.id == connection.id)
        {
            let message = self.tf("ai.route.duplicate_id", &[("id", &connection.id)]);
            return Err(message);
        }
        catalogue.retire_listed_context(&connection.id);
        catalogue.connections.push(connection);
        Ok(())
    }

    /// A new connection with a free id and the local default URL, ready for the page to edit.
    pub fn new_catalogue_connection(&self) -> ProviderConnection {
        self.new_connection_for(&self.settings.agent.model_catalog)
    }

    /// The same, for a catalogue the caller holds.
    pub fn new_connection_for(
        &self,
        catalogue: &rc_core::model_catalog::ModelCatalog,
    ) -> ProviderConnection {
        self.new_connection_of_kind(catalogue, providers::ProviderKind::Ollama)
    }

    pub fn new_connection_of_kind(
        &self,
        catalogue: &rc_core::model_catalog::ModelCatalog,
        kind: providers::ProviderKind,
    ) -> ProviderConnection {
        let mut index = catalogue.connections.len() + 1;
        loop {
            let id = format!("connection-{index}");
            if !catalogue
                .connections
                .iter()
                .any(|connection| connection.id == id)
            {
                let mut connection = ProviderConnection {
                    kind,
                    ..ProviderConnection::new(id, kind.default_url())
                };
                if kind == providers::ProviderKind::LocalMaxxer {
                    connection.executable = providers::default_localmaxxer_executable()
                        .map(|path| path.to_string_lossy().to_string());
                    connection.models_dir = providers::default_localmaxxer_models_dir()
                        .map(|path| path.to_string_lossy().to_string());
                }
                return connection;
            }
            index += 1;
        }
    }

    /// Definitions discovered from bundled presets and the owner's profile directory.
    ///
    /// Reads only small JSON files; no definition is executed and no provider is contacted.
    pub fn provider_definitions(&self) -> rc_core::provider_definition::ProviderDefinitionCatalog {
        rc_core::provider_definition::ProviderDefinitionCatalog::load_in(&[
            crate::paths::providers_dir(),
            self.config_dir().join("providers"),
        ])
    }

    /// Whether `definition_id` can currently be used to create a connection.
    pub fn definition_availability(&self, definition_id: &str) -> DefinitionAvailability {
        let catalog = self.provider_definitions();
        let Some(loaded) = catalog.find(definition_id) else {
            return DefinitionAvailability::Missing;
        };
        if !self
            .settings
            .plugins
            .is_enabled(&rc_core::provider_definition::definition_plugin_id(
                definition_id,
            ))
        {
            return DefinitionAvailability::Disabled;
        }
        let integration = rc_core::provider_definition::integration(&loaded.definition);
        if integration.is_usable() {
            DefinitionAvailability::Available
        } else {
            DefinitionAvailability::Incompatible(integration.as_str().to_string())
        }
    }

    /// Add a connection from one declarative definition to a catalogue draft.
    ///
    /// The definition stays data: the owner still decides credentials, pricing and locality.
    /// A duplicate connection id is disambiguated by `connection_from`, never replaced.
    pub fn add_definition_connection(
        &self,
        catalogue: &mut rc_core::model_catalog::ModelCatalog,
        definition: &rc_core::provider_definition::ProviderDefinition,
    ) -> Result<ProviderConnection, String> {
        if !rc_core::provider_definition::integration(definition).is_usable() {
            return Err(self.tf(
                "ai.generic.definition_incompatible",
                &[
                    ("id", &definition.id),
                    (
                        "reason",
                        rc_core::provider_definition::integration(definition).as_str(),
                    ),
                ],
            ));
        }
        let connection = rc_core::provider_definition::connection_from(definition, catalogue)
            .map_err(|error| error.to_string())?;
        self.add_connection_to(catalogue, connection.clone())?;
        Ok(connection)
    }

    /// Add a manually specified model identifier to a connection.
    ///
    /// The identifier is remembered on the connection (so discovery keeps offering it when
    /// `/v1/models` is unavailable) and becomes a catalogue model the owner can select. If the
    /// binding already exists it is reused and enabled rather than duplicated.
    pub fn add_manual_model_to(
        &self,
        catalogue: &mut rc_core::model_catalog::ModelCatalog,
        connection_id: &str,
        model_id: &str,
        enabled: bool,
    ) -> Result<String, String> {
        let model_id = model_id.trim();
        if model_id.is_empty() {
            return Err(self.t("ai.generic.model_id_required"));
        }
        if !catalogue
            .connections
            .iter()
            .any(|connection| connection.id == connection_id)
        {
            return Err(self.tf("ai.route.unknown_connection", &[("id", connection_id)]));
        }
        if let Some(existing) = catalogue
            .models
            .iter()
            .find(|model| model.connection_id == connection_id && model.model_id == model_id)
        {
            let id = existing.id.clone();
            self.edit_catalogue(catalogue, |catalogue| {
                if let Some(model) = catalogue.models.iter_mut().find(|m| m.id == id) {
                    model.enabled = enabled;
                }
                remember_manual_model(catalogue, connection_id, model_id);
            })?;
            return Ok(id);
        }
        let mut id = format!("{connection_id}:{model_id}");
        let mut suffix = 2;
        while catalogue.models.iter().any(|model| model.id == id) {
            id = format!("{connection_id}:{model_id}#{suffix}");
            suffix += 1;
        }
        self.edit_catalogue(catalogue, |catalogue| {
            remember_manual_model(catalogue, connection_id, model_id);
            catalogue.models.push(rc_core::model_catalog::ModelProfile {
                id: id.clone(),
                connection_id: connection_id.to_string(),
                model_id: model_id.to_string(),
                enabled,
                capabilities: BTreeSet::from([rc_core::model_catalog::Capability::Text]),
                ..rc_core::model_catalog::ModelProfile::default()
            });
        })?;
        Ok(id)
    }

    /// Check one connection without changing the catalogue: validates, lists models when the
    /// server supports it, and returns how many identifiers are usable.
    ///
    /// Returns an owner-readable error for the common failure modes (server not running,
    /// rejected credentials, missing endpoint, incompatible response).
    pub fn test_provider_connection(
        &self,
        connection: &ProviderConnection,
    ) -> Result<usize, String> {
        if connection.kind != providers::ProviderKind::LocalMaxxer
            && self.connection_reaches_remote(connection)
            && !self.settings.agent.allow_remote_models
        {
            return Err(self.t("ai.strata.remote_denied"));
        }
        let provider = self.provider_for_connection(connection)?;
        let now = chrono::Local::now().timestamp();
        let models = match provider.list_models() {
            Ok(models) => {
                if let Some(surface) = provider.last_surface() {
                    self.provider_surfaces
                        .borrow_mut()
                        .insert(connection.id.clone(), surface);
                }
                let observed = provider.last_model_listing();
                let _ = self.record_listing_outcome(
                    &self.settings.agent.model_catalog,
                    connection,
                    observed,
                    &models,
                    now,
                );
                self.record_connection_reachable(
                    connection,
                    "a connection test listed models",
                    rc_core::provider_evidence::EvidenceSource::ProviderListing,
                    now,
                );
                models
            }
            Err(error) => {
                let observed = provider.last_model_listing();
                if matches!(
                    observed,
                    Some(
                        rc_core::provider_evidence::ModelListingSource::ManualFallback
                            | rc_core::provider_evidence::ModelListingSource::UnsupportedEndpoint
                    )
                ) {
                    let _ = self.record_listing_outcome(
                        &self.settings.agent.model_catalog,
                        connection,
                        observed,
                        &[],
                        now,
                    );
                }
                self.record_provider_error_health(
                    connection,
                    &error,
                    rc_core::provider_evidence::EvidenceSource::ProviderListing,
                    now,
                );
                return Err(self.tf(
                    "ai.route.discover_failed",
                    &[("id", &connection.id), ("reason", &error.to_string())],
                ));
            }
        };
        Ok(models.len())
    }

    /// True when a connection sends metadata requests off this machine.
    pub(crate) fn connection_reaches_remote(&self, connection: &ProviderConnection) -> bool {
        !connection.looks_local()
            && matches!(
                connection.kind,
                providers::ProviderKind::Strata
                    | providers::ProviderKind::DeepSeek
                    | providers::ProviderKind::OllamaCloud
                    | providers::ProviderKind::OpenAiCompatible
            )
    }

    /// Remove a connection; models that pointed at it keep their evidence and stop resolving.
    ///
    /// The models are deliberately left in place: deleting a connection must not silently delete
    /// the owner's price, quotas or evidence for the models behind it.
    pub fn remove_catalogue_connection(&mut self, id: &str) -> bool {
        if Model::remove_connection_from(&mut self.settings.agent.model_catalog, id) {
            self.mark_settings_dirty();
            true
        } else {
            false
        }
    }

    /// Remove a connection from whichever catalogue the caller holds.
    pub fn remove_connection_from(
        catalogue: &mut rc_core::model_catalog::ModelCatalog,
        id: &str,
    ) -> bool {
        let before = catalogue.connections.len();
        catalogue
            .connections
            .retain(|connection| connection.id != id);
        catalogue.connections.len() != before
    }

    /// Turn the egress switch on or off. Only the owner may do this.
    pub fn set_allow_remote_models(&mut self, allow: bool) {
        if self.settings.agent.allow_remote_models != allow {
            self.settings.agent.allow_remote_models = allow;
            self.mark_settings_dirty();
        }
    }

    pub fn allow_remote_models(&self) -> bool {
        self.settings.agent.allow_remote_models
    }

    /// Ask one connection what it currently offers and record the answer as evidence.
    ///
    /// A provider that does not answer changes nothing: a failed list is a failed list, not an
    /// empty catalogue. Models the server stopped advertising are reported, never removed.
    pub fn discover_models(&mut self, connection_id: &str) -> CommandOutcome {
        let mut catalogue = std::mem::take(&mut self.settings.agent.model_catalog);
        let outcome = self.discover_connection_in(&mut catalogue, connection_id);
        self.settings.agent.model_catalog = catalogue;
        match outcome {
            Ok(note) => {
                self.mark_settings_dirty();
                self.report(note);
                CommandOutcome::Ok
            }
            Err(message) => {
                self.report_error(&message);
                CommandOutcome::Failed(message)
            }
        }
    }

    /// Discovery for a catalogue the caller holds (the options dialog edits a draft).
    ///
    /// Returns the sentence describing the run, or the reason it did nothing.
    pub fn discover_connection_in(
        &self,
        catalogue: &mut rc_core::model_catalog::ModelCatalog,
        connection_id: &str,
    ) -> Result<String, String> {
        let Some(connection) = catalogue
            .connections
            .iter()
            .find(|connection| connection.id == connection_id)
            .cloned()
        else {
            return Err(self.tf("ai.route.unknown_connection", &[("id", connection_id)]));
        };
        // A discovery request to a provider this device does not host is a disclosure like any
        // other, whether the provider is a local Strata server on another machine or a hosted API.
        let reaches_remote = self.connection_reaches_remote(&connection);
        if reaches_remote && !self.settings.agent.allow_remote_models {
            return Err(self.t("ai.strata.remote_denied"));
        }
        let provider = self.provider_for_connection(&connection)?;
        let now = chrono::Local::now().timestamp();
        let listed = match provider.list_models() {
            Ok(listed) => listed,
            Err(error) => {
                let observation = provider.last_model_listing();
                if matches!(
                    observation,
                    Some(
                        rc_core::provider_evidence::ModelListingSource::ManualFallback
                            | rc_core::provider_evidence::ModelListingSource::UnsupportedEndpoint
                    )
                ) {
                    let _ =
                        self.record_listing_outcome(catalogue, &connection, observation, &[], now);
                }
                self.record_provider_error_health(
                    &connection,
                    &error,
                    rc_core::provider_evidence::EvidenceSource::ProviderListing,
                    now,
                );
                return Err(self.tf(
                    "ai.route.discover_failed",
                    &[("id", connection_id), ("reason", &error.to_string())],
                ));
            }
        };
        if let Some(surface) = provider.last_surface() {
            self.provider_surfaces
                .borrow_mut()
                .insert(connection.id.clone(), surface);
        }
        let listing_observation = provider.last_model_listing();
        let observed = observed_from_provider(&listed);
        let report = providers::observe(catalogue, connection_id, &observed, now)
            .map_err(|error| error.to_string())?;
        let _ =
            self.record_listing_outcome(catalogue, &connection, listing_observation, &listed, now);
        self.record_connection_reachable(
            &connection,
            "model discovery listed models",
            rc_core::provider_evidence::EvidenceSource::ProviderListing,
            now,
        );
        // Discovery must never leave an unsaveable profile behind.
        catalogue.validate().map_err(|error| format!("{error:?}"))?;
        let mut note = self.tf(
            "ai.route.discovered",
            &[
                ("id", connection_id),
                ("added", &report.added.len().to_string()),
                ("refreshed", &report.refreshed.len().to_string()),
                ("missing", &report.missing.len().to_string()),
            ],
        );
        if !report.unmapped.is_empty() {
            let names: Vec<&str> = report.unmapped.iter().map(String::as_str).collect();
            note.push_str(&self.tf("ai.route.unmapped", &[("names", &names.join(", "))]));
        }
        // Newly discovered models arrive switched off, which is worth saying out loud.
        if !report.added.is_empty() {
            note.push_str(&self.t("ai.route.discovered_off"));
        }
        Ok(note)
    }

    /// Detect an installed LocalMaxxer engine, its version/protocol, models and hardware.
    ///
    /// Fills the executable/models directory when they are still empty and returns the
    /// owner-readable summary. This only performs a short engine handshake/probe; it never
    /// loads a model, downloads anything or touches an independently running LocalMaxxer app.
    pub fn detect_localmaxxer(
        &self,
        connection: &ProviderConnection,
    ) -> Result<(Option<String>, Option<String>, String), String> {
        let executable = connection
            .executable_path()
            .map(str::to_string)
            .or_else(|| {
                providers::default_localmaxxer_executable()
                    .map(|path| path.to_string_lossy().to_string())
            })
            .ok_or_else(|| self.t("ai.localmaxxer.missing_executable"))?;
        let models_dir = connection
            .models_directory()
            .map(str::to_string)
            .or_else(|| {
                providers::default_localmaxxer_models_dir()
                    .map(|path| path.to_string_lossy().to_string())
            });
        let info = rc_llm::localmaxxer::inspect_engine(
            std::path::Path::new(&executable),
            models_dir.as_deref().map(std::path::Path::new),
        )
        .map_err(|error| {
            self.tf(
                "ai.localmaxxer.inspect_failed",
                &[("reason", &error.to_string())],
            )
        })?;
        let gpu = info.hardware["hw"]["gpus"][0]["name"]
            .as_str()
            .unwrap_or("?");
        let models = if info.models.is_empty() {
            "—".to_string()
        } else {
            info.models.join(", ")
        };
        let summary = self.tf(
            "ai.localmaxxer.detected",
            &[
                ("version", &info.version),
                ("protocol", &info.protocol.to_string()),
                ("models", &models),
                ("hardware", gpu),
            ],
        );
        Ok((Some(executable), models_dir, summary))
    }

    /// A provider for one configured connection: the injected one in tests, the real client
    /// otherwise. Refuses a URL the transport cannot dial instead of failing at connect time.
    pub fn provider_for_connection(
        &self,
        connection: &ProviderConnection,
    ) -> Result<std::sync::Arc<dyn Provider>, String> {
        if let Some(provider) = &self.ai_provider {
            return Ok(provider.clone());
        }
        connection.validate().map_err(|error| error.to_string())?;
        Ok(self.build_connection_provider(connection, std::time::Duration::from_secs(5), None))
    }

    pub(super) fn build_connection_provider(
        &self,
        connection: &ProviderConnection,
        timeout: std::time::Duration,
        generation_timeout: Option<std::time::Duration>,
    ) -> std::sync::Arc<dyn Provider> {
        std::sync::Arc::from(
            rc_runtime::LlmBackend {
                timeout: Some(timeout),
                generation_timeout,
                proxy: self.settings.proxy.clone(),
                credentials: self.provider_credentials([connection]),
                ..rc_runtime::LlmBackend::default()
            }
            .provider_for_connection(connection),
        )
    }

    pub(super) fn provider_credentials<'a>(
        &self,
        connections: impl IntoIterator<Item = &'a ProviderConnection>,
    ) -> rc_runtime::dispatch::ProviderCredentials {
        let mut credentials = rc_runtime::dispatch::ProviderCredentials::default();
        for connection in connections {
            // A credential is looked up by kind, connection and endpoint, so a key stored for one
            // destination is never offered to another. Only kinds that authenticate are read: a
            // local inference server has no key to find.
            let authenticates = matches!(
                connection.kind,
                providers::ProviderKind::Strata
                    | providers::ProviderKind::DeepSeek
                    | providers::ProviderKind::OllamaCloud
                    | providers::ProviderKind::OpenAiCompatible
            );
            if authenticates
                && let Ok(slot) = connection.provider_secret_id()
                && let Ok(Some(key)) = self.secrets.get(&slot)
            {
                credentials.insert(slot, key);
            }
        }
        credentials
    }

    /// Presence of one connection's key in the active owner wallet, using exactly the slot
    /// inference uses. Only a status leaves this function; no key characters, length or
    /// fingerprint is ever returned.
    pub fn provider_key_status_for_connection(
        &self,
        connection: &ProviderConnection,
    ) -> ProviderKeyStatus {
        let Ok(slot) = connection.provider_secret_id() else {
            return ProviderKeyStatus::Unavailable;
        };
        if self
            .pending_secrets
            .iter()
            .any(|(pending, _)| pending == &slot)
        {
            return ProviderKeyStatus::Locked;
        }
        if self.secrets_exist() && !self.secrets_unlocked() {
            return ProviderKeyStatus::Locked;
        }
        match self.secrets.get(&slot) {
            Ok(Some(secret)) if !secret.is_empty() => ProviderKeyStatus::Stored,
            Ok(_) => ProviderKeyStatus::Missing,
            Err(_) => ProviderKeyStatus::Unavailable,
        }
    }

    pub fn provider_key_generation(&self) -> u64 {
        self.provider_key_generation
    }

    /// Forget cached status after a wallet or credential change; the next explicit refresh
    /// computes fresh presence.
    pub fn invalidate_provider_key_statuses(&mut self) {
        self.provider_key_generation = self.provider_key_generation.wrapping_add(1);
        self.provider_key_statuses.clear();
    }

    /// Refresh every connection's presence on open/rebind/wallet change. Returns the new
    /// generation; callers may ignore it because this synchronous reference path applies it.
    pub fn refresh_provider_key_statuses(&mut self, connections: &[ProviderConnection]) -> u64 {
        let generation = self.provider_key_generation.wrapping_add(1);
        self.provider_key_generation = generation;
        let statuses = connections
            .iter()
            .map(|connection| {
                (
                    connection.id.clone(),
                    self.provider_key_status_for_connection(connection),
                )
            })
            .collect();
        self.provider_key_statuses = statuses;
        generation
    }

    /// Apply a status map only when it belongs to the current generation. A stale async
    /// result is ignored instead of overwriting a newer wallet state.
    pub fn apply_provider_key_statuses(
        &mut self,
        generation: u64,
        statuses: std::collections::BTreeMap<String, ProviderKeyStatus>,
    ) -> bool {
        if generation != self.provider_key_generation {
            return false;
        }
        self.provider_key_statuses = statuses;
        true
    }

    pub fn provider_key_status(&self, connection_id: &str) -> Option<ProviderKeyStatus> {
        self.provider_key_statuses.get(connection_id).copied()
    }

    pub fn remember_provider_key(
        &mut self,
        connection: &ProviderConnection,
        key: &str,
    ) -> Result<String, String> {
        // A key is accepted for a local endpoint, or for a hosted kind whose URL is HTTPS: the
        // transport refuses to send a bearer token anywhere else, so accepting it here would only
        // store a credential that could never be used.
        let transport_ok = connection.looks_local()
            || (matches!(
                connection.kind,
                providers::ProviderKind::Strata
                    | providers::ProviderKind::DeepSeek
                    | providers::ProviderKind::OllamaCloud
                    | providers::ProviderKind::OpenAiCompatible
            ) && connection.base_url.trim_start().starts_with("https://"));
        if !transport_ok || key.is_empty() || !key.bytes().all(|byte| byte.is_ascii_graphic()) {
            return Err(self.t("ai.strata.key_invalid"));
        }
        let slot = connection
            .provider_secret_id()
            .map_err(|error| error.to_string())?;
        let previous = self.secrets.get(&slot).ok().flatten();
        if let Err(error) = self.secrets.set(&slot, key) {
            self.invalidate_provider_key_statuses();
            return Err(error.to_string());
        }
        if self.secrets_unlocked() {
            if let Err(error) = self.persist_secrets() {
                // A failed write must not leave the new key visible as stored in memory.
                match previous.as_deref() {
                    Some(old) => {
                        let _ = self.secrets.set(&slot, old);
                    }
                    None => {
                        let _ = self.secrets.delete(&slot);
                    }
                }
                self.invalidate_provider_key_statuses();
                return Err(error);
            }
            self.invalidate_provider_key_statuses();
            Ok(self.t("ai.strata.key_saved"))
        } else {
            self.pending_secrets.retain(|(pending, _)| pending != &slot);
            self.pending_secrets.push((slot, key.to_string()));
            self.invalidate_provider_key_statuses();
            Ok(self.t("dialog.secrets.pending"))
        }
    }

    /// A short description of what the catalogue holds, for the page's summary line.
    pub fn catalogue_summary(&self) -> String {
        self.catalogue_summary_for(&self.settings.agent.model_catalog)
    }

    /// The same summary for a catalogue the caller holds (the options dialog edits a draft).
    pub fn catalogue_summary_for(
        &self,
        catalogue: &rc_core::model_catalog::ModelCatalog,
    ) -> String {
        let enabled = catalogue
            .models
            .iter()
            .filter(|model| model.enabled)
            .count();
        let local = catalogue.models.iter().filter(|model| model.local).count();
        let unmapped: usize = catalogue
            .models
            .iter()
            .filter_map(|model| model.observed.as_ref())
            .map(|observed| observed.unmapped.len())
            .sum();
        self.tf(
            "ai.route.summary",
            &[
                ("connections", &catalogue.connections.len().to_string()),
                ("models", &catalogue.models.len().to_string()),
                ("enabled", &enabled.to_string()),
                ("local", &local.to_string()),
                ("unmapped", &unmapped.to_string()),
            ],
        )
    }

    /// The validation state of the catalogue, as a message the page can show.
    pub fn catalogue_issue(&self) -> Option<String> {
        self.settings
            .agent
            .model_catalog
            .validate()
            .err()
            .map(|error| format!("{error:?}"))
    }
}

/// Remember a manually specified model id on the connection, without duplicating it.
fn remember_manual_model(
    catalogue: &mut rc_core::model_catalog::ModelCatalog,
    connection_id: &str,
    model_id: &str,
) {
    if let Some(connection) = catalogue
        .connections
        .iter_mut()
        .find(|connection| connection.id == connection_id)
    {
        let already = connection
            .manual_models
            .iter()
            .any(|known| known.trim() == model_id);
        if !already {
            connection.manual_models.push(model_id.to_string());
        }
    }
}

/// What a provider advertised, in the form the catalogue records.
///
/// Only the fields a provider actually reports are carried over; nothing is inferred from a model's
/// name or size.
pub(crate) fn observed_from_provider(models: &[rc_llm::Model]) -> Vec<ObservedModel> {
    models
        .iter()
        .filter(|model| !model.id.trim().is_empty())
        .map(|model| ObservedModel {
            model_id: model.id.clone(),
            capabilities: model.capabilities.iter().cloned().collect(),
            parameters: model.parameters.clone(),
            size_bytes: model.size,
            context_tokens: model.context_tokens,
            digest: model.digest.clone(),
        })
        .collect()
}

/// The editing half of the wizard: classification, limits and routes.
///
/// Every setter goes through [`Model::edit_catalogue`], which applies the change to a copy and
/// keeps it only when the whole catalogue still validates. A half-edited profile is therefore
/// impossible to leave behind: an unknown quota id, a route naming a model that is not there, or a
/// price class on a remote model is refused with its reason and nothing changes.
impl Model {
    /// Apply `edit` to `catalogue`, keeping it only when the result validates.
    pub fn edit_catalogue<F>(
        &self,
        catalogue: &mut rc_core::model_catalog::ModelCatalog,
        edit: F,
    ) -> Result<(), String>
    where
        F: FnOnce(&mut rc_core::model_catalog::ModelCatalog),
    {
        let mut candidate = catalogue.clone();
        edit(&mut candidate);
        match candidate.validate() {
            Ok(()) => {
                *catalogue = candidate;
                Ok(())
            }
            Err(error) => Err(self.tf("ai.route.invalid", &[("reason", &format!("{error:?}"))])),
        }
    }

    /// Enable or switch off one model.
    pub fn set_model_enabled(
        &self,
        catalogue: &mut rc_core::model_catalog::ModelCatalog,
        model_id: &str,
        enabled: bool,
    ) -> Result<(), String> {
        self.edit_catalogue(catalogue, |catalogue| {
            if let Some(model) = catalogue.models.iter_mut().find(|m| m.id == model_id) {
                model.enabled = enabled;
            }
        })
    }

    /// Say whether the owner hosts this model. Locality is never inferred from an address.
    pub fn set_model_local(
        &self,
        catalogue: &mut rc_core::model_catalog::ModelCatalog,
        model_id: &str,
        local: bool,
    ) -> Result<(), String> {
        self.edit_catalogue(catalogue, |catalogue| {
            if let Some(model) = catalogue.models.iter_mut().find(|m| m.id == model_id) {
                model.local = local;
                // Price class 0 means "local and free"; a remote model cannot keep it.
                if !local && model.price_class == Some(0) {
                    model.price_class = None;
                }
            }
        })
    }

    /// The owner's relative price class, 0 (local) to 5 (most expensive), or unclassified.
    pub fn set_model_price(
        &self,
        catalogue: &mut rc_core::model_catalog::ModelCatalog,
        model_id: &str,
        price: Option<u8>,
    ) -> Result<(), String> {
        self.edit_catalogue(catalogue, |catalogue| {
            if let Some(model) = catalogue.models.iter_mut().find(|m| m.id == model_id) {
                model.price_class = price;
            }
        })
    }

    /// Effective context and maximum output for one configured model.
    pub fn set_model_limits(
        &self,
        catalogue: &mut rc_core::model_catalog::ModelCatalog,
        model_id: &str,
        context: Option<u64>,
        max_output: Option<u64>,
    ) -> Result<(), String> {
        self.edit_catalogue(catalogue, |catalogue| {
            if let Some(model) = catalogue.models.iter_mut().find(|m| m.id == model_id) {
                model.context_tokens = context;
                model.max_output_tokens = max_output;
            }
        })
    }

    /// The quotas a model draws on, from a comma-separated list (`shared-hour, daily`).
    pub fn set_model_quotas(
        &self,
        catalogue: &mut rc_core::model_catalog::ModelCatalog,
        model_id: &str,
        text: &str,
    ) -> Result<(), String> {
        let ids = split_list(text);
        self.edit_catalogue(catalogue, |catalogue| {
            if let Some(model) = catalogue.models.iter_mut().find(|m| m.id == model_id) {
                model.quota_ids = ids;
            }
        })
    }

    /// Add a quota with a free id and a documented default; returns the id for the page to show.
    pub fn add_quota(&self, catalogue: &mut rc_core::model_catalog::ModelCatalog) -> String {
        let mut index = catalogue.quotas.len() + 1;
        loop {
            let id = format!("quota-{index}");
            if !catalogue.quotas.iter().any(|quota| quota.id == id) {
                let quota = rc_core::model_catalog::TokenQuota {
                    id: id.clone(),
                    tokens: 100_000,
                    period: rc_core::model_catalog::QuotaPeriod::Month,
                    window: rc_core::model_catalog::QuotaWindow::Calendar,
                };
                catalogue.quotas.push(quota);
                return id;
            }
            index += 1;
        }
    }

    /// Remove a quota and detach it from every model that used it.
    pub fn remove_quota(
        catalogue: &mut rc_core::model_catalog::ModelCatalog,
        quota_id: &str,
    ) -> bool {
        let before = catalogue.quotas.len();
        catalogue.quotas.retain(|quota| quota.id != quota_id);
        if catalogue.quotas.len() == before {
            return false;
        }
        for model in catalogue.models.iter_mut() {
            model.quota_ids.retain(|id| id != quota_id);
        }
        true
    }

    /// Set a quota's allowance and reset semantics.
    pub fn set_quota(
        &self,
        catalogue: &mut rc_core::model_catalog::ModelCatalog,
        quota_id: &str,
        tokens: u64,
        period: rc_core::model_catalog::QuotaPeriod,
        window: rc_core::model_catalog::QuotaWindow,
    ) -> Result<(), String> {
        self.edit_catalogue(catalogue, |catalogue| {
            if let Some(quota) = catalogue.quotas.iter_mut().find(|q| q.id == quota_id) {
                quota.tokens = tokens;
                quota.period = period;
                quota.window = window;
            }
        })
    }

    /// Add an empty route for `task`; refuses a duplicate name.
    pub fn add_route(
        &self,
        catalogue: &mut rc_core::model_catalog::ModelCatalog,
        task: &str,
    ) -> Result<(), String> {
        let task = task.trim().to_string();
        if task.is_empty() {
            return Err(self.t("ai.route.task_needed"));
        }
        if catalogue.routes.iter().any(|route| route.task == task) {
            return Err(self.tf("ai.route.duplicate_route", &[("task", &task)]));
        }
        self.edit_catalogue(catalogue, |catalogue| {
            catalogue
                .routes
                .push(rc_core::model_catalog::RoutingPreference {
                    task,
                    ..rc_core::model_catalog::RoutingPreference::default()
                });
        })
    }

    /// Remove a route (the models it named stay in the catalogue).
    pub fn remove_route(catalogue: &mut rc_core::model_catalog::ModelCatalog, task: &str) -> bool {
        let before = catalogue.routes.len();
        catalogue.routes.retain(|route| route.task != task);
        catalogue.routes.len() != before
    }

    /// The ordered models of a route, from a comma-separated list; the first one wins.
    pub fn set_route_models(
        &self,
        catalogue: &mut rc_core::model_catalog::ModelCatalog,
        task: &str,
        text: &str,
    ) -> Result<(), String> {
        let ids = split_list(text);
        self.edit_catalogue(catalogue, |catalogue| {
            if let Some(route) = catalogue.routes.iter_mut().find(|r| r.task == task) {
                route.model_ids = ids;
            }
        })
    }

    /// What the route does when nothing in it is eligible.
    pub fn set_route_action(
        catalogue: &mut rc_core::model_catalog::ModelCatalog,
        task: &str,
        action: rc_core::model_catalog::ExhaustedAction,
    ) {
        if let Some(route) = catalogue.routes.iter_mut().find(|r| r.task == task) {
            route.on_exhausted = action;
        }
    }

    /// Whether a verified equivalent binding may replace an unavailable primary.
    pub fn set_route_prefer_equivalent(
        catalogue: &mut rc_core::model_catalog::ModelCatalog,
        task: &str,
        prefer: bool,
    ) {
        if let Some(route) = catalogue.routes.iter_mut().find(|r| r.task == task) {
            route.prefer_equivalent = prefer;
        }
    }

    /// Ask the router the same question the chat asks, for a sample request.
    ///
    /// This is the wizard's "why": it returns the decision, including which candidates were
    /// skipped and why, so a page can show the consequence of an edit before it is saved.
    pub fn preview_route(
        &self,
        catalogue: &rc_core::model_catalog::ModelCatalog,
        ledger: Option<&rc_core::quota::QuotaLedger>,
        task: &str,
        prompt_tokens: u64,
    ) -> rc_core::routing::Decision {
        let effective;
        let catalogue = if task == "chat" {
            effective = rc_core::ai_configuration::effective_chat_catalogue(
                &self.settings.agent,
                catalogue,
            );
            &effective
        } else {
            catalogue
        };
        let workload = rc_core::routing::Workload {
            task: task.to_string(),
            prompt_tokens,
            max_output_tokens: rc_runtime::dispatch::DEFAULT_MAX_OUTPUT_TOKENS,
            requires: [rc_core::model_catalog::Capability::Text]
                .into_iter()
                .collect(),
            allow_remote: self.settings.agent.allow_remote_models,
        };
        match ledger {
            Some(ledger) => rc_core::routing::choose(
                catalogue,
                ledger,
                &workload,
                chrono::Local::now().timestamp(),
            ),
            None => {
                let empty = rc_core::quota::QuotaLedger::new(&catalogue.quotas);
                match empty {
                    Ok(empty) => rc_core::routing::choose(
                        catalogue,
                        &empty,
                        &workload,
                        chrono::Local::now().timestamp(),
                    ),
                    // A catalogue whose limits do not even load cannot be previewed; the caller
                    // shows the validation error instead of a made-up decision.
                    Err(_) => rc_core::routing::Decision::NoRoute {
                        task: task.to_string(),
                        fallback_task: None,
                    },
                }
            }
        }
    }
}

impl Model {
    /// One sentence describing what the router would do for `task` right now.
    ///
    /// The page shows this under every route, so an edit is visible before it is saved and a
    /// refusal is never a surprise at chat time.
    pub fn preview_line(
        &self,
        catalogue: &rc_core::model_catalog::ModelCatalog,
        ledger: Option<&rc_core::quota::QuotaLedger>,
        task: &str,
    ) -> String {
        let decision = self.preview_route(catalogue, ledger, task, 1_000);
        let locality = |local: bool| {
            if local {
                self.t("ai.route.local")
            } else {
                self.t("ai.route.remote")
            }
        };
        let price = |price: Option<u8>| match price {
            Some(price) => price.to_string(),
            None => self.t("ai.route.unpriced"),
        };
        let decision_text = match &decision {
            rc_core::routing::Decision::Chosen {
                model_id, reason, ..
            } => self.tf(
                "ai.route.preview_chosen",
                &[
                    ("model", model_id),
                    ("preference", &reason.preference.to_string()),
                    ("locality", &locality(reason.local)),
                    ("price", &price(reason.price_class)),
                ],
            ),
            rc_core::routing::Decision::NoRoute { task, .. } => {
                self.tf("ai.route.no_route", &[("task", task)])
            }
            other => {
                let mut text = self.t("ai.route.preview_none");
                let skipped = other.skipped();
                if !skipped.is_empty() {
                    let reasons: Vec<String> = skipped
                        .iter()
                        .map(|skip| {
                            format!("{} ({})", skip.model_id, self.refusal_message(&skip.reason))
                        })
                        .collect();
                    text.push_str(&self.tf("ai.route.skips", &[("reasons", &reasons.join("; "))]));
                }
                text
            }
        };
        self.tf("ai.route.preview", &[("decision", &decision_text)])
    }
}

/// Split a comma- or semicolon-separated list, dropping blanks and duplicates.
pub fn split_list(text: &str) -> Vec<String> {
    let mut seen = std::collections::BTreeSet::new();
    text.split([',', ';'])
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .filter(|part| seen.insert((*part).to_string()))
        .map(str::to_string)
        .collect()
}

/// Automatic model assignment (Phase 39.10): the proposal and what confirming it writes.
///
/// The whole point is that the owner does not have to reason about context windows, price classes,
/// quotas and provider availability to get a working configuration. The reasoning happens in
/// [`rc_core::model_assignment`] — one headless contract, shared with the project lifecycle and the
/// runtime — and this file only gathers the facts that live in the application: what the ledger has
/// left, and what the local lifecycle last observed.
///
/// Two rules are visible in the shape of this code. Nothing is written by [`Self::propose_assignments`]
/// — it takes `&self` and returns data, so cancelling a proposal is simply not using it. And confirming
/// goes through [`Self::set_route_models`], the same validating setter the page uses by hand, so a
/// confirmed proposal and a typed route are the same kind of record in the same store.
impl Model {
    /// Build the proposal and put it in front of the owner, for review.
    ///
    /// Nothing is written here: this is the action that *starts* the review. Cancelling the review
    /// afterwards leaves the catalogue exactly as it was.
    pub fn open_assignment_review(&mut self) -> CommandOutcome {
        let proposal = self.propose_assignments();
        if proposal.is_empty() {
            let text = self.t("assignment.empty");
            self.report_error(text.clone());
            return CommandOutcome::Failed(text);
        }
        self.assignment_review = Some(crate::ui::assignment_review::AssignmentReview::new(
            proposal,
        ));
        let text = self.t("assignment.opened");
        self.report(text);
        CommandOutcome::Ok
    }

    /// True while the owner is reviewing a proposal.
    pub fn assignment_review_open(&self) -> bool {
        self.assignment_review.is_some()
    }

    /// Propose an assignment of the available models to the owner's responsibilities.
    ///
    /// Reads the catalogue, the quota ledger and the last lifecycle observation. Sends nothing, starts
    /// nothing and writes nothing.
    pub fn propose_assignments(&mut self) -> rc_core::model_assignment::Proposal {
        self.propose_assignments_for(&rc_core::model_assignment::Responsibility::ALL)
    }

    /// The same proposal, for a chosen set of responsibilities.
    pub fn propose_assignments_for(
        &mut self,
        responsibilities: &[rc_core::model_assignment::Responsibility],
    ) -> rc_core::model_assignment::Proposal {
        // The ledger is loaded before the catalogue is borrowed: loading it may touch the disk, and a
        // proposal must work from the facts it read rather than from a borrow that outlives them.
        let ledger = self.quota_ledger().ok().flatten();
        let catalogue = &self.settings.agent.model_catalog;
        let now = chrono::Local::now().timestamp();
        // Never wait here: a proposal is drawn from a settings page, and the ledger may be busy with a
        // model that is generating. A busy ledger means the allowance is *unknown*, which the proposal
        // already reports as an uncertainty rather than as an empty quota.
        let locked = ledger.as_ref().and_then(|ledger| match ledger.try_lock() {
            Ok(guard) => Some(guard),
            Err(std::sync::TryLockError::Poisoned(poisoned)) => Some(poisoned.into_inner()),
            Err(std::sync::TryLockError::WouldBlock) => None,
        });
        let remaining = |profile: &rc_core::model_catalog::ModelProfile| -> Option<u64> {
            let ledger = locked.as_deref()?;
            let mut tightest: Option<u64> = None;
            for quota_id in &profile.quota_ids {
                match ledger.remaining(quota_id, now) {
                    rc_core::quota::Remaining::Known { tokens, .. } => {
                        tightest = Some(tightest.map_or(tokens, |current| current.min(tokens)));
                    }
                    // An unknown allowance is not an unlimited one: the candidate keeps `None`, and the
                    // proposal reports the uncertainty instead of guessing.
                    rc_core::quota::Remaining::Unknown(_) => {}
                }
            }
            tightest
        };
        let candidates: Vec<rc_core::model_assignment::Candidate> = catalogue
            .models
            .iter()
            .map(|profile| {
                let availability = self.assignment_availability(&profile.connection_id);
                rc_core::model_assignment::Candidate::from_catalogue(catalogue, profile)
                    .with_quota(remaining(profile))
                    .with_availability(availability)
                    .with_reachability(self.assignment_reachability(&profile.connection_id))
            })
            .collect();
        rc_core::model_assignment::propose(
            &candidates,
            responsibilities,
            &rc_core::model_assignment::locks_in(catalogue),
            now,
        )
    }

    /// What the last lifecycle observation said about this connection, as an availability.
    ///
    /// A hosted connection is not a local engine: nothing about starting applies to it, and the answer
    /// is "ready" in the sense that this build has no reason to think otherwise. A local connection the
    /// lifecycle has observed as stopped is where the difference between an authorized repeat start and
    /// a reviewed one matters — and it is reported, not acted on.
    fn assignment_availability(
        &self,
        connection_id: &str,
    ) -> rc_core::model_assignment::Availability {
        use rc_core::model_assignment::Availability;
        let Some(connection) = self
            .settings
            .agent
            .model_catalog
            .connections
            .iter()
            .find(|connection| connection.id == connection_id)
        else {
            return Availability::Unavailable;
        };
        if connection.is_hosted_kind() || !super::local_service::startable_kind(connection.kind) {
            return Availability::Ready;
        }
        match self.service_states.get(connection_id) {
            Some(rc_runtime::local_service::ServiceState::Stopped) => {
                let authorized = connection
                    .startup
                    .as_ref()
                    .is_some_and(|startup| startup.automatic && startup.approved());
                if authorized {
                    Availability::StartableAuthorized
                } else {
                    Availability::StartableWithReview {
                        startup_seconds: None,
                    }
                }
            }
            // Something else answers on that port: starting a second server would fight it.
            Some(rc_runtime::local_service::ServiceState::Foreign { .. }) => {
                Availability::Unavailable
            }
            // Running, booting, or not yet examined. Not examined is *unknown*, which the reachability
            // fact reports; it is not evidence that the engine is down.
            _ => Availability::Ready,
        }
    }

    /// What the lifecycle observed about whether this connection answers, when it observed anything.
    fn assignment_reachability(&self, connection_id: &str) -> Option<bool> {
        match self.service_states.get(connection_id) {
            Some(rc_runtime::local_service::ServiceState::Ready { .. }) => Some(true),
            Some(rc_runtime::local_service::ServiceState::Stopped) => Some(false),
            Some(rc_runtime::local_service::ServiceState::Foreign { .. }) => Some(true),
            _ => None,
        }
    }

    /// One line naming the work each proposed model would take, for the shared-model case.
    pub fn assignment_shared_line(&self, proposal: &rc_core::model_assignment::Proposal) -> String {
        let shared = proposal.shared_models();
        shared
            .iter()
            .filter(|(_, count)| *count > 1)
            .map(|(model_id, count)| {
                let roles = proposal
                    .responsibilities_of(model_id)
                    .into_iter()
                    .map(|role| self.t(role.label_key()))
                    .collect::<Vec<String>>()
                    .join(", ");
                self.tf(
                    "assignment.shared",
                    &[
                        ("model", model_id),
                        ("count", &count.to_string()),
                        ("roles", &roles),
                    ],
                )
            })
            .collect::<Vec<String>>()
            .join(" ")
    }

    /// Write the reviewed assignments into the catalogue.
    ///
    /// `accepted` names the responsibilities the owner confirmed, so an unchecked row changes nothing.
    /// Each one becomes an ordinary route through the validating setter: the proposal's choice first, its
    /// eligible alternatives after it, and the route keeps its existing flags. A locked route is skipped
    /// entirely — the owner already decided it, and a proposal is not allowed to overwrite a lock.
    pub fn accept_assignments(
        &mut self,
        proposal: &rc_core::model_assignment::Proposal,
        accepted: &[rc_core::model_assignment::Responsibility],
    ) -> CommandOutcome {
        let mut catalogue = std::mem::take(&mut self.settings.agent.model_catalog);
        let mut written = 0usize;
        let mut refusal: Option<String> = None;
        for assignment in &proposal.assignments {
            let role = assignment.requirement.responsibility;
            if !accepted.contains(&role) || assignment.locked {
                continue;
            }
            let Some(chosen) = &assignment.chosen else {
                continue;
            };
            let mut ids = vec![chosen.model_id.clone()];
            for alternative in &assignment.alternatives {
                if !ids.contains(&alternative.model_id) {
                    ids.push(alternative.model_id.clone());
                }
            }
            let task = role.code().to_string();
            if !catalogue.routes.iter().any(|route| route.task == task) {
                match self.add_route(&mut catalogue, &task) {
                    Ok(()) => {}
                    Err(message) => {
                        refusal = Some(message);
                        continue;
                    }
                }
            }
            match self.set_route_models(&mut catalogue, &task, &ids.join(", ")) {
                Ok(()) => {
                    if let Some(route) =
                        catalogue.routes.iter_mut().find(|route| route.task == task)
                    {
                        route.reasoning = chosen.generation.reasoning.clone();
                    }
                    written += 1;
                }
                Err(message) => refusal = Some(message),
            }
        }
        self.settings.agent.model_catalog = catalogue;
        if written > 0 {
            self.mark_settings_dirty();
        }
        match (written, refusal) {
            (0, Some(message)) => {
                self.report_error(message.clone());
                CommandOutcome::Failed(message)
            }
            (0, None) => CommandOutcome::None,
            (count, _) => {
                let text = self.tf("assignment.saved", &[("count", &count.to_string())]);
                self.report(text);
                CommandOutcome::Ok
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rc_core::config::Settings;
    use rc_core::location::Location;
    use rc_core::providers::ProviderKind;
    use rc_core::secrets::SecretStore;
    use rc_llm::{ChatReply, ChatRequest, LlmError, Model as LlmModel};
    use std::sync::{Arc, Mutex};

    /// A provider that lists a fixed catalogue and never answers a question.
    struct ListingProvider {
        models: Vec<LlmModel>,
        error: Option<String>,
    }

    impl std::fmt::Debug for ListingProvider {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("ListingProvider")
        }
    }

    impl Provider for ListingProvider {
        fn kind(&self) -> &'static str {
            "ollama"
        }
        fn base_url(&self) -> &str {
            "http://127.0.0.1:11434"
        }
        fn list_models(&self) -> Result<Vec<LlmModel>, LlmError> {
            match &self.error {
                Some(error) => Err(LlmError::new(error.clone())),
                None => Ok(self.models.clone()),
            }
        }
        fn chat(&self, _request: &ChatRequest) -> Result<ChatReply, LlmError> {
            Err(LlmError::new("this provider only lists models"))
        }
    }

    /// The real English pack, so a failed assertion shows the sentence a person would read.
    fn english_model(dir: &std::path::Path) -> Model {
        let locale_dir =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../rc-i18n/locales");
        let strings = crate::i18n::TranslatorStrings::discover(&locale_dir, "en");
        Model::boot(
            Settings::default(),
            Box::new(strings),
            Location::local(dir),
            Location::local(dir),
        )
    }

    fn model_listing(models: Vec<LlmModel>) -> (Model, Mutex<Vec<String>>) {
        let dir = tempfile::tempdir().unwrap();
        let mut model = english_model(dir.path());
        model.config_dir_override = Some(dir.path().to_path_buf());
        model.settings.agent.model_catalog =
            rc_core::model_catalog::ModelCatalog::with_legacy_connection("ollama", "").unwrap();
        model.ai_provider = Some(Arc::new(ListingProvider {
            models,
            error: None,
        }));
        (model, Mutex::new(Vec::new()))
    }

    fn listed(id: &str, capabilities: &[&str]) -> LlmModel {
        LlmModel {
            id: id.into(),
            size: Some(1_024),
            digest: None,
            parameters: Some("1B".into()),
            capabilities: capabilities.iter().map(|c| (*c).to_string()).collect(),
            context_tokens: None,
        }
    }

    #[test]
    fn a_connection_is_added_with_a_free_id_and_refused_when_it_collides() {
        let (mut model, _) = model_listing(Vec::new());
        let fresh = model.new_catalogue_connection();
        assert_eq!(fresh.id, "connection-2", "the legacy id is taken");
        assert!(fresh.looks_local());
        model.add_catalogue_connection(fresh.clone()).unwrap();
        assert_eq!(model.catalogue_connections().len(), 2);
        assert!(model.settings_dirty);
        let error = model.add_catalogue_connection(fresh).unwrap_err();
        assert!(error.contains("connection-2"), "message: {error}");
        // A URL the transport cannot dial is refused before it is stored. `https` is a
        // transported scheme now, so the refusal rests on a scheme with no adapter, while
        // an HTTPS connection — what a reviewed remote analysis needs — is accepted.
        let mut broken = model.new_catalogue_connection();
        broken.base_url = "ftp://models.example.com".into();
        assert!(model.add_catalogue_connection(broken).is_err());
        assert_eq!(model.catalogue_connections().len(), 2);
        let mut remote = model.new_catalogue_connection();
        remote.base_url = "https://models.example.com".into();
        assert!(model.add_catalogue_connection(remote).is_ok());
        assert_eq!(model.catalogue_connections().len(), 3);
    }

    #[test]
    fn discovery_records_evidence_and_switches_new_models_off() {
        let (mut model, _) = model_listing(vec![
            listed("tiny:1b", &["completion", "tools", "sparkle"]),
            listed("big:7b", &["completion"]),
        ]);
        assert!(matches!(
            model.discover_models("default"),
            CommandOutcome::Ok
        ));
        let catalogue = &model.settings.agent.model_catalog;
        assert_eq!(catalogue.models.len(), 2);
        let tiny = catalogue
            .models
            .iter()
            .find(|model| model.model_id == "tiny:1b")
            .expect("the advertised model was recorded");
        assert!(!tiny.enabled, "a discovered model waits for the owner");
        assert!(!tiny.local, "locality is the owner's decision");
        let observed = tiny.observed.as_ref().expect("evidence is dated");
        assert_eq!(
            observed.unmapped,
            ["sparkle".to_string()].into_iter().collect(),
            "an unknown capability name is kept verbatim"
        );
        assert!(model.status.contains("default"), "{}", model.status);
        assert!(model.status.contains("sparkle"), "{}", model.status);
    }

    #[test]
    fn a_failed_listing_leaves_the_catalogue_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let mut model = english_model(dir.path());
        model.config_dir_override = Some(dir.path().to_path_buf());
        model.settings.agent.model_catalog =
            rc_core::model_catalog::ModelCatalog::with_legacy_connection("ollama", "").unwrap();
        model.ai_provider = Some(Arc::new(ListingProvider {
            models: Vec::new(),
            error: Some("connection refused".into()),
        }));
        assert!(matches!(
            model.discover_models("default"),
            CommandOutcome::Failed(_)
        ));
        assert!(model.settings.agent.model_catalog.models.is_empty());
        assert!(!model.settings_dirty, "a failure is not a change to save");
        assert!(
            model
                .last_error
                .clone()
                .unwrap_or_default()
                .contains("connection refused"),
            "the reason is reported"
        );
    }

    #[test]
    fn discovery_never_touches_a_price_a_quota_or_an_owner_choice() {
        let (mut model, _) = model_listing(vec![listed("tiny:1b", &["completion"])]);
        let catalogue = &mut model.settings.agent.model_catalog;
        catalogue.models.push(rc_core::model_catalog::ModelProfile {
            id: "mine".into(),
            connection_id: "default".into(),
            model_id: "tiny:1b".into(),
            enabled: true,
            local: true,
            price_class: Some(0),
            quota_ids: Vec::new(),
            ..rc_core::model_catalog::ModelProfile::default()
        });
        model.discover_models("default");
        let mine = model
            .settings
            .agent
            .model_catalog
            .models
            .iter()
            .find(|entry| entry.id == "mine")
            .unwrap();
        assert!(mine.enabled && mine.local);
        assert_eq!(mine.price_class, Some(0));
        assert!(mine.observed.is_some(), "the evidence is refreshed");
        assert_eq!(
            model.settings.agent.model_catalog.models.len(),
            1,
            "the same binding is not added twice"
        );
    }

    #[test]
    fn catalogue_discovery_refreshes_reported_context_without_overwriting_the_owner() {
        let mut first = listed("tiny:1b", &["completion"]);
        first.context_tokens = std::num::NonZeroU64::new(1_048_576);
        first.digest = Some("fixture-one".into());
        let (mut model, _) = model_listing(vec![first.clone()]);
        assert_eq!(model.discover_models("default"), CommandOutcome::Ok);
        let profile = &mut model.settings.agent.model_catalog.models[0];
        assert_eq!(profile.effective_context_tokens(), Some(1_048_576));
        assert!(profile.observed.as_ref().unwrap().observed_at > 0);
        profile.context_tokens = Some(524_288);
        profile.max_output_tokens = Some(262_144);

        first.context_tokens = std::num::NonZeroU64::new(131_072);
        first.digest = Some("fixture-two".into());
        model.ai_provider = Some(Arc::new(ListingProvider {
            models: vec![first],
            error: None,
        }));
        assert_eq!(model.discover_models("default"), CommandOutcome::Ok);
        let observed = &model.settings.agent.model_catalog.models[0];
        assert_eq!(observed.context_tokens, Some(524_288));
        assert_eq!(observed.max_output_tokens, Some(262_144));
        assert_eq!(observed.effective_context_tokens(), Some(131_072));
        assert_eq!(
            observed.observed.as_ref().unwrap().digest.as_deref(),
            Some("fixture-two")
        );

        let mut replacement = model.catalogue_connections()[0].clone();
        replacement.base_url = "https://replacement.example".into();
        assert!(model.remove_catalogue_connection("default"));
        model.add_catalogue_connection(replacement).unwrap();
        let rebound = &model.settings.agent.model_catalog.models[0];
        assert_eq!(rebound.reported_context_tokens(), None);
        assert_eq!(rebound.context_tokens, Some(524_288));
    }

    #[test]
    fn a_connection_can_be_removed_without_deleting_its_models() {
        let (mut model, _) = model_listing(vec![listed("tiny:1b", &["completion"])]);
        model.discover_models("default");
        assert_eq!(model.settings.agent.model_catalog.models.len(), 1);
        assert!(model.remove_catalogue_connection("default"));
        assert!(model.catalogue_connections().is_empty());
        assert_eq!(
            model.settings.agent.model_catalog.models.len(),
            1,
            "removing a server does not delete the owner's model configuration"
        );
        assert!(!model.remove_catalogue_connection("default"));
        // A model whose connection is gone no longer resolves, and the page can say so.
        assert!(model.catalogue_issue().is_some() || !model.routing_enabled());
    }

    #[test]
    fn the_summary_counts_what_the_page_shows() {
        let (mut model, _) = model_listing(vec![listed("tiny:1b", &["completion"])]);
        model.discover_models("default");
        model.settings.agent.model_catalog.models[0].enabled = true;
        model.settings.agent.model_catalog.models[0].local = true;
        let summary = model.catalogue_summary();
        assert!(summary.contains('1'), "message: {summary}");
        assert!(!model.allow_remote_models(), "egress is off by default");
        model.set_allow_remote_models(true);
        assert!(model.allow_remote_models());
        assert!(model.settings_dirty);
    }

    #[test]
    fn classification_and_limits_are_validated_before_they_are_kept() {
        let (model, _) = model_listing(Vec::new());
        let mut catalogue =
            rc_core::model_catalog::ModelCatalog::with_legacy_connection("ollama", "").unwrap();
        catalogue.models.push(rc_core::model_catalog::ModelProfile {
            id: "mine".into(),
            connection_id: "default".into(),
            model_id: "tiny:1b".into(),
            enabled: false,
            ..rc_core::model_catalog::ModelProfile::default()
        });
        model
            .set_model_enabled(&mut catalogue, "mine", true)
            .unwrap();
        assert!(catalogue.models[0].enabled);
        model.set_model_local(&mut catalogue, "mine", true).unwrap();
        model
            .set_model_price(&mut catalogue, "mine", Some(0))
            .unwrap();
        assert_eq!(catalogue.models[0].price_class, Some(0));
        // A price class of zero belongs to a local model only.
        model
            .set_model_local(&mut catalogue, "mine", false)
            .unwrap();
        assert_eq!(
            catalogue.models[0].price_class, None,
            "a remote model cannot stay in the local price class"
        );
        // An impossible limit is refused and the catalogue keeps its previous state.
        let before = catalogue.clone();
        assert!(
            model
                .set_model_limits(&mut catalogue, "mine", Some(100), Some(1_000))
                .is_err(),
            "an output reserve larger than the context is refused"
        );
        assert_eq!(catalogue, before);
        model
            .set_model_limits(&mut catalogue, "mine", Some(8_192), Some(512))
            .unwrap();
        assert_eq!(catalogue.models[0].max_output_tokens, Some(512));
        // A quota reference that does not exist is refused too.
        assert!(
            model
                .set_model_quotas(&mut catalogue, "mine", "ghost")
                .is_err()
        );
        assert!(catalogue.models[0].quota_ids.is_empty());
    }

    #[test]
    fn quotas_can_be_added_attached_and_removed_without_leaving_references() {
        let (model, _) = model_listing(Vec::new());
        let mut catalogue =
            rc_core::model_catalog::ModelCatalog::with_legacy_connection("ollama", "").unwrap();
        catalogue.models.push(rc_core::model_catalog::ModelProfile {
            id: "mine".into(),
            connection_id: "default".into(),
            model_id: "tiny:1b".into(),
            ..rc_core::model_catalog::ModelProfile::default()
        });
        let id = model.add_quota(&mut catalogue);
        assert_eq!(id, "quota-1");
        model
            .set_model_quotas(&mut catalogue, "mine", " quota-1 ,quota-1 ")
            .unwrap();
        assert_eq!(catalogue.models[0].quota_ids, vec!["quota-1".to_string()]);
        assert_eq!(catalogue.validate(), Ok(()));
        model
            .set_quota(
                &mut catalogue,
                "quota-1",
                5_000,
                rc_core::model_catalog::QuotaPeriod::Hour,
                rc_core::model_catalog::QuotaWindow::Rolling,
            )
            .unwrap();
        assert_eq!(catalogue.quotas[0].tokens, 5_000);
        // Removing the quota detaches it, so nothing dangles.
        assert!(Model::remove_quota(&mut catalogue, "quota-1"));
        assert!(catalogue.models[0].quota_ids.is_empty());
        assert_eq!(catalogue.validate(), Ok(()));
        assert!(!Model::remove_quota(&mut catalogue, "quota-1"));
        // A zero allowance is refused by validation.
        let id = model.add_quota(&mut catalogue);
        assert!(
            model
                .set_quota(
                    &mut catalogue,
                    &id,
                    0,
                    rc_core::model_catalog::QuotaPeriod::Day,
                    rc_core::model_catalog::QuotaWindow::Calendar,
                )
                .is_err()
        );
        assert_eq!(catalogue.quotas[0].tokens, 100_000);
    }

    #[test]
    fn a_route_is_ordered_by_the_owner_and_previewed_before_it_is_saved() {
        let (model, _) = model_listing(Vec::new());
        let mut catalogue =
            rc_core::model_catalog::ModelCatalog::with_legacy_connection("ollama", "").unwrap();
        for (id, provider_model) in [("first", "a:1b"), ("second", "b:1b")] {
            catalogue.models.push(rc_core::model_catalog::ModelProfile {
                id: id.into(),
                connection_id: "default".into(),
                model_id: provider_model.into(),
                enabled: true,
                local: true,
                capabilities: [rc_core::model_catalog::Capability::Text]
                    .into_iter()
                    .collect(),
                ..rc_core::model_catalog::ModelProfile::default()
            });
        }
        model.add_route(&mut catalogue, "chat").unwrap();
        assert!(
            model.add_route(&mut catalogue, "chat").is_err(),
            "a duplicate is refused"
        );
        model
            .set_route_models(&mut catalogue, "chat", "second, first")
            .unwrap();
        assert_eq!(
            catalogue.routes[0].model_ids,
            vec!["second".to_string(), "first".to_string()]
        );
        let preview = model.preview_line(&catalogue, None, "chat");
        assert!(
            preview.contains("second"),
            "the first listed model wins: {preview}"
        );
        // A route naming a model that is not there is refused.
        let before = catalogue.clone();
        assert!(
            model
                .set_route_models(&mut catalogue, "chat", "ghost")
                .is_err()
        );
        assert_eq!(catalogue, before);
        Model::set_route_action(
            &mut catalogue,
            "chat",
            rc_core::model_catalog::ExhaustedAction::Wait,
        );
        Model::set_route_prefer_equivalent(&mut catalogue, "chat", true);
        assert_eq!(
            catalogue.routes[0].on_exhausted,
            rc_core::model_catalog::ExhaustedAction::Wait
        );
        assert!(catalogue.routes[0].prefer_equivalent);
        assert!(Model::remove_route(&mut catalogue, "chat"));
        assert!(!Model::remove_route(&mut catalogue, "chat"));
        // Chat has a safe local default, but other unlisted workloads do not.
        let preview = model.preview_line(&catalogue, None, "chat");
        assert!(preview.contains("first"), "{preview}");
        let preview = model.preview_line(&catalogue, None, "coding");
        assert!(
            preview.contains("no route"),
            "the line names the missing route: {preview}"
        );
    }

    #[test]
    fn a_workload_list_splits_on_commas_and_drops_repeats() {
        assert_eq!(
            split_list(" a, b ;; a ,,c "),
            vec!["a".to_string(), "b".to_string(), "c".to_string()]
        );
        assert!(split_list("  ").is_empty());
    }

    #[test]
    fn an_advertised_model_becomes_an_observed_record() {
        let observed = observed_from_provider(&[listed("a:1b", &["completion", "vision"])]);
        assert_eq!(observed.len(), 1);
        assert_eq!(observed[0].model_id, "a:1b");
        assert_eq!(observed[0].size_bytes, Some(1_024));
        assert_eq!(
            observed[0].capabilities,
            ["completion".to_string(), "vision".to_string()]
                .into_iter()
                .collect()
        );
        // A nameless entry is dropped rather than recorded as an unusable model.
        assert!(observed_from_provider(&[listed("  ", &[])]).is_empty());
    }

    fn key_connection(id: &str, url: &str) -> ProviderConnection {
        ProviderConnection {
            id: id.into(),
            kind: ProviderKind::DeepSeek,
            base_url: url.into(),
            ..ProviderConnection::default()
        }
    }

    fn key_model() -> (tempfile::TempDir, Model) {
        let dir = tempfile::tempdir().unwrap();
        let mut model = english_model(dir.path());
        model.config_dir_override = Some(dir.path().to_path_buf());
        model.settings.agent.model_catalog.connections = vec![
            key_connection("work", "https://api.deepseek.com"),
            key_connection("personal", "https://api.deepseek.com"),
        ];
        (dir, model)
    }

    struct PanicProvider;
    impl std::fmt::Debug for PanicProvider {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("PanicProvider")
        }
    }
    impl Provider for PanicProvider {
        fn kind(&self) -> &'static str {
            "deepseek"
        }
        fn base_url(&self) -> &str {
            "https://api.deepseek.com"
        }
        fn list_models(&self) -> Result<Vec<LlmModel>, LlmError> {
            panic!("provider traffic must not happen for key status")
        }
        fn chat(&self, _request: &ChatRequest) -> Result<ChatReply, LlmError> {
            panic!("provider traffic must not happen for key status")
        }
    }

    struct UnavailableStore;
    impl rc_core::secrets::SecretStore for UnavailableStore {
        fn get(&self, _account: &str) -> rc_core::CoreResult<Option<String>> {
            Err(rc_core::CoreError::Config("wallet unavailable".into()))
        }
        fn set(&mut self, _account: &str, _secret: &str) -> rc_core::CoreResult<()> {
            Err(rc_core::CoreError::Config("wallet unavailable".into()))
        }
        fn delete(&mut self, _account: &str) -> rc_core::CoreResult<()> {
            Err(rc_core::CoreError::Config("wallet unavailable".into()))
        }
        fn source(&self) -> rc_core::secrets::SecretSource {
            rc_core::secrets::SecretSource::Missing
        }
        fn accounts(&self) -> Vec<String> {
            Vec::new()
        }
    }

    #[test]
    fn provider_key_status_covers_absent_saved_replaced_removed_restart_and_isolation() {
        let (dir, mut model) = key_model();
        model.ai_provider = Some(Arc::new(PanicProvider));
        let connections = model.settings.agent.model_catalog.connections.clone();
        model.refresh_provider_key_statuses(&connections);
        assert_eq!(
            model.provider_key_status("work"),
            Some(ProviderKeyStatus::Missing)
        );
        assert_eq!(
            model.provider_key_status("personal"),
            Some(ProviderKeyStatus::Missing)
        );
        assert_eq!(model.t(ProviderKeyStatus::Missing.key()), "No key stored");

        // No wallet yet: saving a key is pending/locked, never reported as persisted storage.
        assert!(
            model
                .remember_provider_key(&connections[0], "sk-work-secret-1")
                .is_ok()
        );
        assert_eq!(
            model.provider_key_status_for_connection(&connections[0]),
            ProviderKeyStatus::Locked
        );
        assert_eq!(
            model.provider_key_status_for_connection(&connections[1]),
            ProviderKeyStatus::Missing
        );
        // Unlock persists the pending key and separates the two connections.
        model.unlock_secrets("passphrase").unwrap();
        model.refresh_provider_key_statuses(&connections);
        assert_eq!(
            model.provider_key_status("work"),
            Some(ProviderKeyStatus::Stored)
        );
        assert_eq!(
            model.provider_key_status("personal"),
            Some(ProviderKeyStatus::Missing)
        );
        assert_eq!(model.t(ProviderKeyStatus::Stored.key()), "Key stored");
        let status_debug = format!("{:?}", model.provider_key_status("work"));
        assert!(!status_debug.contains("sk-work-secret-1"));
        assert!(
            !model
                .settings
                .to_toml()
                .unwrap()
                .contains("sk-work-secret-1")
        );
        assert_eq!(
            model
                .secrets
                .get(&connections[0].provider_secret_id().unwrap())
                .unwrap()
                .as_deref(),
            Some("sk-work-secret-1")
        );

        // Replacement, then removal from the wallet.
        assert!(
            model
                .remember_provider_key(&connections[0], "sk-work-secret-2")
                .is_ok()
        );
        model.refresh_provider_key_statuses(&connections);
        assert_eq!(
            model.provider_key_status("work"),
            Some(ProviderKeyStatus::Stored)
        );
        assert_eq!(
            model
                .secrets
                .get(&connections[0].provider_secret_id().unwrap())
                .unwrap()
                .as_deref(),
            Some("sk-work-secret-2")
        );
        let slot = connections[0].provider_secret_id().unwrap();
        model.secrets.delete(&slot).unwrap();
        model.refresh_provider_key_statuses(&connections);
        assert_eq!(
            model.provider_key_status("work"),
            Some(ProviderKeyStatus::Missing)
        );

        // Restart with the encrypted file: locked is distinct, then unlock restores Stored.
        assert!(
            model
                .remember_provider_key(&connections[0], "sk-work-secret-3")
                .is_ok()
        );
        let settings = model.settings.clone();
        let profile = dir.path().to_path_buf();
        drop(model);
        let mut restarted = Model::boot(
            settings,
            Box::new(crate::i18n::TranslatorStrings::discover(
                &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../rc-i18n/locales"),
                "en",
            )),
            Location::local(&profile),
            Location::local(&profile),
        );
        restarted.config_dir_override = Some(profile);
        let connections = restarted.settings.agent.model_catalog.connections.clone();
        restarted.refresh_provider_key_statuses(&connections);
        assert_eq!(
            restarted.provider_key_status("work"),
            Some(ProviderKeyStatus::Locked)
        );
        assert_eq!(
            restarted.t(ProviderKeyStatus::Locked.key()),
            "Wallet locked"
        );
        restarted.unlock_existing_secrets("passphrase").unwrap();
        assert_eq!(
            restarted.provider_key_status("work"),
            None,
            "wallet change invalidates cache until refresh"
        );
        restarted.refresh_provider_key_statuses(&connections);
        assert_eq!(
            restarted.provider_key_status("work"),
            Some(ProviderKeyStatus::Stored)
        );
        assert_eq!(
            restarted.provider_key_status("personal"),
            Some(ProviderKeyStatus::Missing)
        );

        // Rebinding the endpoint selects a different slot and cannot inherit the old key.
        let mut rebound = connections.clone();
        rebound[0].base_url = "https://api.deepseek.example".into();
        restarted.refresh_provider_key_statuses(&rebound);
        assert_eq!(
            restarted.provider_key_status("work"),
            Some(ProviderKeyStatus::Missing)
        );
        assert_eq!(
            restarted.provider_key_status("personal"),
            Some(ProviderKeyStatus::Missing)
        );

        // Locked/unavailable are reported separately; stale generations are ignored.
        restarted.lock_secrets();
        restarted.refresh_provider_key_statuses(&connections);
        assert_eq!(
            restarted.provider_key_status("work"),
            Some(ProviderKeyStatus::Locked)
        );
        let old_generation = restarted.provider_key_generation();
        restarted.refresh_provider_key_statuses(&connections);
        let mut stale = std::collections::BTreeMap::new();
        stale.insert("work".into(), ProviderKeyStatus::Stored);
        assert!(!restarted.apply_provider_key_statuses(old_generation, stale));
        assert_eq!(
            restarted.provider_key_status("work"),
            Some(ProviderKeyStatus::Locked)
        );
        restarted.unlock_existing_secrets("passphrase").unwrap();
        restarted.set_secret_store(Box::new(UnavailableStore));
        restarted.refresh_provider_key_statuses(&connections);
        assert_eq!(
            restarted.provider_key_status("work"),
            Some(ProviderKeyStatus::Unavailable)
        );
        assert_eq!(
            restarted.t(ProviderKeyStatus::Unavailable.key()),
            "Wallet unavailable"
        );
    }

    #[test]
    fn failed_key_writes_never_report_stored_and_old_keys_survive() {
        let (dir, mut model) = key_model();
        model.unlock_secrets("passphrase").unwrap();
        let connections = model.settings.agent.model_catalog.connections.clone();
        // Make persistence fail after the in-memory set by pointing the wallet path at a directory.
        model.secrets_path_override = Some(dir.path().to_path_buf());
        let error = model
            .remember_provider_key(&connections[0], "sk-failed-secret")
            .unwrap_err();
        assert!(!error.is_empty());
        model.refresh_provider_key_statuses(&connections);
        assert_eq!(
            model.provider_key_status("work"),
            Some(ProviderKeyStatus::Missing)
        );

        // With a previous key, a failed replacement keeps the old stored state.
        model.secrets_path_override = None;
        model.unlock_existing_secrets("passphrase").unwrap();
        let mut store = rc_core::secrets::MemoryStore::new();
        store
            .set(&connections[0].provider_secret_id().unwrap(), "sk-old")
            .unwrap();
        model.set_secret_store(Box::new(store));
        model.secret_passphrase = Some("passphrase2".into());
        model.secrets_path_override = Some(dir.path().to_path_buf());
        assert!(
            model
                .remember_provider_key(&connections[0], "sk-new")
                .is_err()
        );
        model.refresh_provider_key_statuses(&connections);
        assert_eq!(
            model.provider_key_status("work"),
            Some(ProviderKeyStatus::Stored)
        );
        assert_eq!(
            model
                .secrets
                .get(&connections[0].provider_secret_id().unwrap())
                .unwrap()
                .as_deref(),
            Some("sk-old"),
            "a failed replacement restores the previous key"
        );
    }
}
