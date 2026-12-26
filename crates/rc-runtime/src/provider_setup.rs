//! Dynamic Setup Guide tree built from existing configuration steps, provider definitions,
//! active provider packages and passive capability inspection (Milestone 2B).
//!
//! Everything here is data and passive inspection: building or searching the tree never contacts
//! a provider, starts an engine, loads a model, executes a plugin or changes configuration. A
//! declarative `setup.chapter` contribution is rendered only for connections whose
//! `definition_id` and protocol match the package and only while the package is enabled and
//! compatible; it has no executable content or permission grants.

use crate::configuration::ConfigLevel;
use crate::provider_inspection::{
    ConnectionInspection, CredentialAvailability, ProviderInspectionService,
};
use rc_core::config::{Plugins, Settings};
use rc_core::provider_definition::{self, ProviderDefinitionCatalog};
use rc_core::provider_operations::{ProviderOperation, builtin};
use rc_core::provider_plugin::{
    HostCompatibility, ProviderPluginCatalog, SetupChapterLevel, protocol_family_of_kind,
};
use rc_core::providers::{ProviderConnection, ProviderKind};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Where one Guide chapter comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GuideChapterSource {
    Builtin,
    Connection,
    Plugin,
}

impl GuideChapterSource {
    pub fn code(self) -> &'static str {
        match self {
            Self::Builtin => "builtin",
            Self::Connection => "connection",
            Self::Plugin => "plugin",
        }
    }
}

/// Passive state of one chapter, derived only from saved configuration and evidence.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GuideChapterStatus {
    Ready,
    NeedsAttention,
    Unavailable,
    Unknown,
}

impl GuideChapterStatus {
    pub fn code(self) -> &'static str {
        match self {
            Self::Ready => "ready",
            Self::NeedsAttention => "needs_attention",
            Self::Unavailable => "unavailable",
            Self::Unknown => "unknown",
        }
    }

    pub fn marker(self) -> &'static str {
        match self {
            Self::Ready => "✓",
            Self::NeedsAttention => "!",
            Self::Unavailable => "×",
            Self::Unknown => "·",
        }
    }
}

/// What the Guide should offer as the next safe action for a chapter.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GuideActionKind {
    None,
    AddConnection,
    OpenSettings,
    ConfigureCredential,
    OpenWallet,
    TestConnection,
    DiscoverModels,
    VerifyCapabilities,
    TestInference,
    EnterManualModel,
    SelectModel,
}

impl GuideActionKind {
    pub fn code(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::AddConnection => "add_connection",
            Self::OpenSettings => "open_settings",
            Self::ConfigureCredential => "configure_credential",
            Self::OpenWallet => "open_wallet",
            Self::TestConnection => "test_connection",
            Self::DiscoverModels => "discover_models",
            Self::VerifyCapabilities => "verify_capabilities",
            Self::TestInference => "test_inference",
            Self::EnterManualModel => "enter_manual_model",
            Self::SelectModel => "select_model",
        }
    }

    pub fn label_key(self) -> &'static str {
        match self {
            Self::None => "setup.action.none",
            Self::AddConnection => "setup.action.add_connection",
            Self::OpenSettings => "setup.action.open_settings",
            Self::ConfigureCredential => "setup.action.configure_credential",
            Self::OpenWallet => "setup.action.open_wallet",
            Self::TestConnection => "setup.action.test_connection",
            Self::DiscoverModels => "setup.action.discover_models",
            Self::VerifyCapabilities => "setup.action.verify_capabilities",
            Self::TestInference => "setup.action.test_inference",
            Self::EnterManualModel => "setup.action.enter_manual_model",
            Self::SelectModel => "setup.action.select_model",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuideChapter {
    /// Stable tree identity. Built-in chapters use `ai.*`; per-service chapters are
    /// `provider:<connection id>` / `provider:<connection id>:<section>`; plugin chapters are
    /// `plugin:<plugin id>:<chapter id>`.
    pub id: String,
    pub parent: Option<String>,
    /// Literal title for connection/plugin content; `title_key` is used by built-in chapters.
    pub title: String,
    pub title_key: Option<String>,
    pub description: String,
    pub description_key: Option<String>,
    pub level: ConfigLevel,
    pub order: u32,
    pub search_terms: Vec<String>,
    pub source: GuideChapterSource,
    pub step_id: Option<String>,
    pub connection_id: Option<String>,
    pub definition_id: Option<String>,
    pub plugin_id: Option<String>,
    pub operations: Vec<String>,
    pub status: GuideChapterStatus,
    pub status_key: Option<String>,
    pub next_action: GuideActionKind,
    /// True when the chapter was contributed by a declarative package (data only).
    pub declarative: bool,
}

impl GuideChapter {
    pub fn visible_at(&self, level: ConfigLevel) -> bool {
        level.allows(self.level)
    }

    /// Searchable text: literal title/description, search terms, operation codes and the linked
    /// configuration step's title/goal aliases.
    pub fn search_blob(&self) -> String {
        let mut parts = vec![
            self.id.clone(),
            self.title.clone(),
            self.description.clone(),
            self.source.code().to_string(),
            self.operations.join(" "),
        ];
        parts.extend(self.search_terms.iter().cloned());
        if let Some(key) = &self.title_key {
            parts.push(key.clone());
        }
        if let Some(step) = self
            .step_id
            .as_deref()
            .and_then(crate::configuration::find_step)
        {
            parts.push(step.title_key.to_string());
            parts.push(step.help_key.to_string());
            parts.extend(step.goal_aliases.iter().map(|alias| (*alias).to_string()));
        }
        if let Some(connection_id) = &self.connection_id {
            parts.push(connection_id.clone());
        }
        if let Some(definition_id) = &self.definition_id {
            parts.push(definition_id.clone());
        }
        parts.join(" ").to_lowercase()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuideTree {
    pub chapters: Vec<GuideChapter>,
    pub problems: Vec<String>,
}

impl GuideTree {
    pub fn find(&self, id: &str) -> Option<&GuideChapter> {
        self.chapters.iter().find(|chapter| chapter.id == id)
    }

    pub fn children(&self, parent: Option<&str>, level: ConfigLevel) -> Vec<&GuideChapter> {
        self.chapters
            .iter()
            .filter(|chapter| chapter.parent.as_deref() == parent && chapter.visible_at(level))
            .collect()
    }

    /// Search by name, purpose and related concepts, filtered by display level.
    pub fn search(&self, query: &str, level: ConfigLevel) -> Vec<&GuideChapter> {
        let query = query.trim().to_lowercase();
        if query.is_empty() {
            return self
                .chapters
                .iter()
                .filter(|chapter| chapter.visible_at(level))
                .collect();
        }
        let terms: Vec<&str> = query.split_whitespace().collect();
        self.chapters
            .iter()
            .filter(|chapter| chapter.visible_at(level))
            .filter(|chapter| {
                let blob = chapter.search_blob();
                terms.iter().all(|term| blob.contains(term))
            })
            .collect()
    }
}

/// Passive input used to derive chapter status/actions for one connection.
fn connection_chapter_state(
    connection: &ProviderConnection,
    report: &ConnectionInspection,
    credential: CredentialAvailability,
) -> (GuideChapterStatus, Option<&'static str>, GuideActionKind) {
    if !connection.enabled {
        return (
            GuideChapterStatus::Unavailable,
            Some("setup.chapter.reason.disabled"),
            GuideActionKind::OpenSettings,
        );
    }
    if connection.needs_credential() {
        match credential {
            CredentialAvailability::Missing => {
                return (
                    GuideChapterStatus::NeedsAttention,
                    Some("setup.chapter.reason.credential_missing"),
                    GuideActionKind::OpenWallet,
                );
            }
            CredentialAvailability::Locked => {
                return (
                    GuideChapterStatus::NeedsAttention,
                    Some("setup.chapter.reason.credential_locked"),
                    GuideActionKind::OpenWallet,
                );
            }
            CredentialAvailability::Unavailable => {
                return (
                    GuideChapterStatus::NeedsAttention,
                    Some("setup.chapter.reason.credential_unavailable"),
                    GuideActionKind::OpenWallet,
                );
            }
            _ => {}
        }
    }
    if let Some(health) = &report.health
        && health.fresh
        && !health.reachable
    {
        return (
            GuideChapterStatus::NeedsAttention,
            Some("setup.chapter.reason.unreachable"),
            GuideActionKind::TestConnection,
        );
    }
    let models: Vec<_> = report.models.iter().collect();
    if models.is_empty() {
        if report
            .operations
            .iter()
            .find(|row| row.operation == ProviderOperation::ListModels)
            .is_some_and(|row| {
                row.verification
                    == crate::provider_inspection::VerificationStatus::ObservedNotSupported
            })
        {
            return (
                GuideChapterStatus::NeedsAttention,
                Some("setup.chapter.reason.manual_model_needed"),
                GuideActionKind::EnterManualModel,
            );
        }
        return (
            GuideChapterStatus::NeedsAttention,
            Some("setup.chapter.reason.no_model"),
            GuideActionKind::DiscoverModels,
        );
    }
    if models.iter().all(|model| !model.enabled) {
        return (
            GuideChapterStatus::NeedsAttention,
            Some("setup.chapter.reason.models_disabled"),
            GuideActionKind::OpenSettings,
        );
    }
    if report
        .operations
        .iter()
        .find(|row| row.operation == ProviderOperation::Generate)
        .is_some_and(|row| !row.verified)
    {
        return (
            GuideChapterStatus::NeedsAttention,
            Some("setup.chapter.reason.not_verified"),
            GuideActionKind::VerifyCapabilities,
        );
    }
    (
        GuideChapterStatus::Ready,
        Some("setup.chapter.reason.ready"),
        GuideActionKind::None,
    )
}

fn provider_has_operation(report: &ConnectionInspection, operation: ProviderOperation) -> bool {
    report.operations.iter().any(|row| {
        row.operation == operation
            && (row.resolution.is_supported()
                || matches!(
                    row.resolution.availability,
                    rc_core::provider_operations::Availability::RequiresAuthorization { .. }
                ))
    })
}

fn chapter(
    id: impl Into<String>,
    parent: Option<&str>,
    title_key: &str,
    level: ConfigLevel,
    order: u32,
) -> GuideChapter {
    GuideChapter {
        id: id.into(),
        parent: parent.map(str::to_string),
        title: String::new(),
        title_key: Some(title_key.to_string()),
        description: String::new(),
        description_key: None,
        level,
        order,
        search_terms: Vec::new(),
        source: GuideChapterSource::Builtin,
        step_id: None,
        connection_id: None,
        definition_id: None,
        plugin_id: None,
        operations: Vec::new(),
        status: GuideChapterStatus::Unknown,
        status_key: None,
        next_action: GuideActionKind::None,
        declarative: false,
    }
}

fn plugin_level(level: SetupChapterLevel) -> ConfigLevel {
    match level {
        SetupChapterLevel::Simple => ConfigLevel::Simple,
        SetupChapterLevel::Advanced => ConfigLevel::Advanced,
        SetupChapterLevel::Full => ConfigLevel::Full,
    }
}

/// Build the dynamic Guide tree from saved configuration, installed definitions/packages,
/// previously collected evidence and passive capability inspection. No network or process probe
/// happens here.
#[allow(clippy::too_many_arguments)]
pub fn build_guide_tree(
    settings: &Settings,
    plugins_settings: &Plugins,
    plugin_root: &Path,
    definition_dirs: &[PathBuf],
    host_version: &str,
    evidence_path: Option<&Path>,
    credentials: &BTreeMap<String, CredentialAvailability>,
    now: i64,
) -> GuideTree {
    let mut tree = GuideTree::default();
    let service = ProviderInspectionService::new(
        &settings.agent.model_catalog,
        plugins_settings,
        plugin_root,
        definition_dirs,
        host_version,
        evidence_path,
        now,
    );
    let definitions = ProviderDefinitionCatalog::load_in(definition_dirs);
    let plugin_catalog = ProviderPluginCatalog::discover_in(plugin_root);
    let host = HostCompatibility::new(host_version);
    tree.problems.extend(
        definitions
            .problems
            .iter()
            .map(|problem| format!("provider definition {}: {}", problem.file, problem.reason)),
    );
    tree.problems.extend(
        plugin_catalog
            .problems
            .iter()
            .map(|problem| format!("provider package: {}", problem.reason)),
    );

    // Built-in logical structure under the existing AI category heading.
    let mut roots = vec![
        chapter(
            "ai.overview",
            Some("category:ai"),
            "setup.chapter.overview",
            ConfigLevel::Simple,
            10,
        ),
        chapter(
            "ai.add_provider",
            Some("category:ai"),
            "setup.chapter.add_provider",
            ConfigLevel::Simple,
            20,
        ),
        chapter(
            "ai.services",
            Some("category:ai"),
            "setup.chapter.services",
            ConfigLevel::Simple,
            30,
        ),
        chapter(
            "ai.defaults",
            Some("category:ai"),
            "setup.chapter.defaults",
            ConfigLevel::Simple,
            40,
        ),
        chapter(
            "ai.routing",
            Some("category:ai"),
            "setup.chapter.routing",
            ConfigLevel::Advanced,
            50,
        ),
        chapter(
            "ai.usage",
            Some("category:ai"),
            "setup.chapter.usage",
            ConfigLevel::Simple,
            60,
        ),
        chapter(
            "ai.diagnostics",
            Some("category:ai"),
            "setup.chapter.diagnostics",
            ConfigLevel::Simple,
            70,
        ),
        chapter(
            "ai.history",
            Some("category:ai"),
            "setup.chapter.history",
            ConfigLevel::Full,
            80,
        ),
    ];
    for node in &mut roots {
        node.status = GuideChapterStatus::Ready;
        node.search_terms = vec!["ai".into(), "models".into(), "providers".into()];
    }
    if let Some(add) = roots.iter_mut().find(|node| node.id == "ai.add_provider") {
        add.next_action = GuideActionKind::AddConnection;
    }
    if let Some(defaults) = roots.iter_mut().find(|node| node.id == "ai.defaults") {
        defaults.step_id = Some("ai.routing.default".into());
    }
    if let Some(routing) = roots.iter_mut().find(|node| node.id == "ai.routing") {
        routing.step_id = Some("ai.routing.default".into());
    }
    if let Some(diagnostics) = roots.iter_mut().find(|node| node.id == "ai.diagnostics") {
        diagnostics.step_id = Some("ai.diagnostics".into());
    }
    if let Some(history) = roots.iter_mut().find(|node| node.id == "ai.history") {
        history.description_key = Some("setup.chapter.history.help".into());
    }
    tree.chapters.extend(roots);

    // Known built-in services without a configured connection.
    for (kind, title_key, terms) in [
        (
            ProviderKind::Ollama,
            "setup.provider.ollama",
            "ollama local".to_string(),
        ),
        (
            ProviderKind::Strata,
            "setup.provider.strata",
            "strata engine desktop".to_string(),
        ),
        (
            ProviderKind::LocalMaxxer,
            "setup.provider.localmaxxer",
            "localmaxxer lmx engine".to_string(),
        ),
    ] {
        if settings
            .agent
            .model_catalog
            .connections
            .iter()
            .any(|connection| connection.kind == kind)
        {
            continue;
        }
        let source = builtin::for_kind(kind);
        let mut known = chapter(
            format!("known:{}", kind.label()),
            Some("ai.services"),
            title_key,
            ConfigLevel::Simple,
            100,
        );
        known.description_key = Some("setup.chapter.known.not_configured".into());
        known.search_terms = terms.split_whitespace().map(str::to_string).collect();
        known.operations = source
            .operations
            .iter()
            .filter(|entry| entry.availability.is_declared_supported())
            .map(|entry| entry.operation.as_str().to_string())
            .collect();
        known.status = GuideChapterStatus::NeedsAttention;
        known.status_key = Some("setup.chapter.reason.not_configured".into());
        known.next_action = GuideActionKind::AddConnection;
        tree.chapters.push(known);
    }

    // Declarative provider definitions not yet represented by a connection.
    for loaded in definitions.definitions.iter() {
        let definition = &loaded.definition;
        if settings
            .agent
            .model_catalog
            .connections
            .iter()
            .any(|connection| connection.definition_id.as_deref() == Some(definition.id.as_str()))
        {
            continue;
        }
        if !provider_definition::integration(definition).is_usable() {
            continue;
        }
        let mut known = chapter(
            format!("known:definition:{}", definition.id),
            Some("ai.services"),
            "",
            ConfigLevel::Simple,
            110,
        );
        known.title_key = None;
        known.title = definition.display_name.clone();
        known.description = definition.description.clone().unwrap_or_default();
        known.description_key = Some("setup.chapter.known.not_configured".into());
        known.definition_id = Some(definition.id.clone());
        known.step_id = Some("ai.connection.url".into());
        known.search_terms = vec![
            definition.id.clone(),
            definition.engine.as_str().to_string(),
            definition.base_url.clone(),
        ];
        known.status = GuideChapterStatus::NeedsAttention;
        known.status_key = Some("setup.chapter.reason.not_configured".into());
        known.next_action = GuideActionKind::AddConnection;
        tree.chapters.push(known);
    }

    // Configured connections, one chapter per instance, with definition-scoped extensions.
    for connection in &settings.agent.model_catalog.connections {
        let credential = credentials.get(&connection.id).copied().unwrap_or_else(|| {
            if connection.needs_credential() {
                CredentialAvailability::Missing
            } else {
                CredentialAvailability::NotRequired
            }
        });
        let report = match service.inspect_connection(&connection.id, None, credential) {
            Ok(report) => report,
            Err(error) => {
                tree.problems
                    .push(format!("connection {}: {error}", connection.id));
                continue;
            }
        };
        let (status, status_key, next_action) =
            connection_chapter_state(connection, &report, credential);
        let title = report.display_name.clone();
        let operations: Vec<String> = report
            .operations
            .iter()
            .filter(|row| {
                row.resolution.is_supported()
                    || matches!(
                        row.resolution.availability,
                        rc_core::provider_operations::Availability::RequiresAuthorization { .. }
                    )
            })
            .map(|row| row.operation.as_str().to_string())
            .collect();
        let provider_id = format!("provider:{}", connection.id);
        let base_order = 200u32;
        let mut provider = chapter(
            provider_id.clone(),
            Some("ai.services"),
            "",
            ConfigLevel::Simple,
            base_order,
        );
        provider.title_key = None;
        provider.title = title;
        provider.description = format!(
            "{} · {} · {}",
            connection.kind.label(),
            connection.base_url,
            report.definition.state.code()
        );
        provider.source = GuideChapterSource::Connection;
        provider.connection_id = Some(connection.id.clone());
        provider.definition_id = connection.definition_id.clone();
        provider.step_id = Some("ai.connection.url".into());
        provider.search_terms = vec![
            connection.id.clone(),
            connection.kind.label().to_string(),
            connection.definition_id.clone().unwrap_or_default(),
        ];
        provider.operations = operations;
        provider.status = status;
        provider.status_key = status_key.map(str::to_string);
        provider.next_action = next_action;
        tree.chapters.push(provider);

        // Sections assembled from the operations the effective suppliers actually provide.
        let has_models = provider_has_operation(&report, ProviderOperation::ListModels)
            || provider_has_operation(&report, ProviderOperation::GetModelInfo)
            || provider_has_operation(&report, ProviderOperation::Generate)
            || !report.models.is_empty();
        let has_context = provider_has_operation(&report, ProviderOperation::GetContextLimit)
            || provider_has_operation(&report, ProviderOperation::SetContextSize)
            || provider_has_operation(&report, ProviderOperation::GetSupportedParameters)
            || !report.models.is_empty();
        let has_performance = provider_has_operation(&report, ProviderOperation::ProbeHardware)
            || provider_has_operation(&report, ProviderOperation::GetMemoryUsage)
            || provider_has_operation(&report, ProviderOperation::SetCpuThreads)
            || provider_has_operation(&report, ProviderOperation::SetGpuOffload)
            || provider_has_operation(&report, ProviderOperation::SetIdleUnload)
            || provider_has_operation(&report, ProviderOperation::SetMemoryPolicy)
            || provider_has_operation(&report, ProviderOperation::RunBenchmark)
            || matches!(
                connection.kind,
                ProviderKind::LocalMaxxer | ProviderKind::Ollama | ProviderKind::Strata
            );
        let sections = [
            (
                "connection",
                "setup.chapter.section.connection",
                ConfigLevel::Advanced,
                true,
            ),
            (
                "models",
                "setup.chapter.section.models",
                ConfigLevel::Advanced,
                has_models,
            ),
            (
                "context",
                "setup.chapter.section.context",
                ConfigLevel::Full,
                has_context,
            ),
            (
                "performance",
                "setup.chapter.section.performance",
                ConfigLevel::Full,
                has_performance,
            ),
            (
                "diagnostics",
                "setup.chapter.section.diagnostics",
                ConfigLevel::Advanced,
                true,
            ),
        ];
        for (index, (suffix, title_key, level, present)) in sections.into_iter().enumerate() {
            if !present {
                continue;
            }
            let mut section = chapter(
                format!("{provider_id}:{suffix}"),
                Some(&provider_id),
                title_key,
                level,
                base_order + 1 + index as u32,
            );
            section.source = GuideChapterSource::Connection;
            section.connection_id = Some(connection.id.clone());
            section.definition_id = connection.definition_id.clone();
            section.step_id = Some(
                match suffix {
                    "models" => "ai.model.add",
                    "context" => "ai.model.context",
                    "diagnostics" => "ai.diagnostics",
                    _ => "ai.connection.url",
                }
                .to_string(),
            );
            section.status = status;
            section.status_key = status_key.map(str::to_string);
            section.search_terms = vec![connection.id.clone(), suffix.to_string()];
            if suffix == "diagnostics" {
                section.next_action = GuideActionKind::VerifyCapabilities;
            } else if suffix == "models" {
                section.next_action = match next_action {
                    GuideActionKind::EnterManualModel => GuideActionKind::EnterManualModel,
                    GuideActionKind::DiscoverModels => GuideActionKind::DiscoverModels,
                    _ => GuideActionKind::None,
                };
            }
            tree.chapters.push(section);
        }

        // Declarative setup.chapter contributions, scoped to this definition and protocol only.
        let Some(definition_id) = connection.definition_id.as_deref() else {
            continue;
        };
        for plugin in plugin_catalog.for_definition(definition_id) {
            if !plugins_settings.is_enabled(&plugin.id) {
                continue;
            }
            let verdict = plugin.compatibility_against(&host);
            if matches!(
                verdict,
                rc_core::provider_plugin::CompatibilityVerdict::Incompatible(_)
            ) {
                continue;
            }
            if plugin.definition.protocol != protocol_family_of_kind(connection.kind) {
                continue;
            }
            for contribution in &plugin.setup_chapters {
                if let Some(operation) = contribution.operation
                    && !provider_has_operation(&report, operation)
                {
                    continue;
                }
                let id = format!("plugin:{}:{}", plugin.id, contribution.id);
                let mut node = chapter(
                    id,
                    Some(&provider_id),
                    "",
                    plugin_level(contribution.level),
                    contribution.order,
                );
                node.title_key = None;
                node.title = contribution.title.clone();
                node.description = contribution.description.clone().unwrap_or_default();
                node.source = GuideChapterSource::Plugin;
                node.connection_id = Some(connection.id.clone());
                node.definition_id = Some(definition_id.to_string());
                node.plugin_id = Some(plugin.id.clone());
                node.declarative = true;
                node.operations = contribution
                    .operation
                    .map(|operation| vec![operation.as_str().to_string()])
                    .unwrap_or_else(|| {
                        plugin
                            .operations
                            .iter()
                            .map(|entry| entry.operation.as_str().to_string())
                            .collect()
                    });
                node.search_terms = contribution
                    .search_terms
                    .iter()
                    .cloned()
                    .chain([
                        plugin.id.clone(),
                        plugin.name.clone(),
                        definition_id.to_string(),
                        connection.id.clone(),
                    ])
                    .collect();
                node.status = status;
                node.status_key = status_key.map(str::to_string);
                node.next_action = GuideActionKind::None;
                tree.chapters.push(node);
            }
        }
    }

    // Final deterministic order: parent/order/id.
    tree.chapters
        .sort_by(|left, right| (left.order, &left.id).cmp(&(right.order, &right.id)));
    tree
}

#[cfg(test)]
mod tests {
    use super::*;
    use rc_core::config::Plugins;
    use rc_core::model_catalog::{Capability, ModelCatalog, ModelProfile};
    use rc_core::provider_plugin::PROVIDER_PLUGIN_MANIFEST;

    fn definition_file(profile: &Path, id: &str) {
        let dir = profile.join("providers");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join(format!("{id}.json")),
            format!(
                r#"{{"name":"{id}","engine":"openai","display_name":"{id}","base_url":"http://127.0.0.1:4321/v1","requires_auth":false,"supports_streaming":true,"dynamic_models":false,"models":[{{"name":"small","context_limit":4096}}]}}"#
            ),
        )
        .unwrap();
    }

    fn plugin_file(
        profile: &Path,
        folder: &str,
        plugin_id: &str,
        definition_id: &str,
        chapter_title: &str,
    ) {
        let dir = profile.join("plugins").join("providers").join(folder);
        std::fs::create_dir_all(&dir).unwrap();
        let manifest = format!(
            r#"
schema_version = 1

[plugin]
id = "{plugin_id}"
name = "Fixture extension"
version = "1.0.0"
kind = "declarative"

[compatibility]
api_version = 1

[defines]
id = "{definition_id}"
display_name = "{definition_id}"
protocol = "openai_chat"
base_url = "http://127.0.0.1:4321/v1"
requires_auth = false
dynamic_models = false

[contribution]
priority = 10

[[contribution.operations]]
operation = "generate"

[[setup.chapter]]
id = "performance"
title = "{chapter_title}"
description = "Fixture package chapter"
level = "advanced"
search_terms = ["vram", "gpu", "fixture"]
"#
        );
        std::fs::write(dir.join(PROVIDER_PLUGIN_MANIFEST), manifest).unwrap();
    }

    fn settings_with(connection: Option<ProviderConnection>) -> Settings {
        let mut settings = Settings::default();
        let mut catalogue = ModelCatalog::default();
        if let Some(connection) = connection {
            let id = connection.id.clone();
            catalogue.connections.push(connection);
            catalogue.models.push(ModelProfile {
                id: format!("{id}:small"),
                connection_id: id,
                model_id: "small".into(),
                enabled: true,
                context_tokens: Some(4096),
                capabilities: [Capability::Text].into_iter().collect(),
                ..ModelProfile::default()
            });
        }
        settings.agent.model_catalog = catalogue;
        settings
    }

    #[test]
    fn tree_shows_known_services_offline_and_search_matches_goals() {
        let profile = tempfile::tempdir().unwrap();
        let settings = settings_with(None);
        let dirs = vec![profile.path().join("providers")];
        definition_file(profile.path(), "lm-studio");
        let tree = build_guide_tree(
            &settings,
            &Plugins::default(),
            &profile.path().join("plugins"),
            &dirs,
            "0.1.0",
            None,
            &BTreeMap::new(),
            100,
        );
        assert!(tree.find("ai.add_provider").is_some());
        assert!(tree.find("known:ollama").is_some());
        assert!(tree.find("known:definition:lm-studio").is_some());
        let found = tree.search("endpoint oprava", ConfigLevel::Advanced);
        assert!(
            found
                .iter()
                .any(|node| node.id == "ai.services" || node.id == "known:definition:lm-studio")
        );
    }

    #[test]
    fn plugin_chapter_is_scoped_to_definition_and_hidden_when_disabled_or_incompatible() {
        let profile = tempfile::tempdir().unwrap();
        let dirs = vec![profile.path().join("providers")];
        definition_file(profile.path(), "lm-studio");
        definition_file(profile.path(), "jan");
        plugin_file(
            profile.path(),
            "lm-ext",
            "acme.lm",
            "lm-studio",
            "LM Studio performance",
        );
        let mut settings = Settings::default();
        settings.agent.model_catalog.connections = vec![
            ProviderConnection {
                id: "lm-1".into(),
                kind: ProviderKind::OpenAiCompatible,
                base_url: "http://127.0.0.1:4321/v1".into(),
                definition_id: Some("lm-studio".into()),
                ..ProviderConnection::default()
            },
            ProviderConnection {
                id: "jan-1".into(),
                kind: ProviderKind::OpenAiCompatible,
                base_url: "http://127.0.0.1:4322/v1".into(),
                definition_id: Some("jan".into()),
                ..ProviderConnection::default()
            },
            ProviderConnection {
                id: "manual".into(),
                kind: ProviderKind::OpenAiCompatible,
                base_url: "http://127.0.0.1:4323/v1".into(),
                ..ProviderConnection::default()
            },
        ];
        let tree = build_guide_tree(
            &settings,
            &Plugins::default(),
            &profile.path().join("plugins"),
            &dirs,
            "0.1.0",
            None,
            &BTreeMap::new(),
            100,
        );
        let chapter = tree
            .find("plugin:acme.lm:performance")
            .expect("plugin chapter");
        assert_eq!(chapter.connection_id.as_deref(), Some("lm-1"));
        assert!(chapter.declarative);
        assert!(tree.find("provider:jan-1").is_some());
        assert!(
            !tree
                .chapters
                .iter()
                .any(|node| node.id == "plugin:acme.lm:performance"
                    && node.connection_id.as_deref() == Some("jan-1"))
        );
        assert!(
            tree.search("vram", ConfigLevel::Advanced)
                .iter()
                .any(|node| node.id == "plugin:acme.lm:performance")
        );

        let mut disabled = Plugins::default();
        disabled.disabled.push("acme.lm".into());
        let hidden = build_guide_tree(
            &settings,
            &disabled,
            &profile.path().join("plugins"),
            &dirs,
            "0.1.0",
            None,
            &BTreeMap::new(),
            100,
        );
        assert!(hidden.find("plugin:acme.lm:performance").is_none());
    }

    #[test]
    fn connection_chapters_are_independent_and_sections_follow_available_operations() {
        let profile = tempfile::tempdir().unwrap();
        let dirs = vec![profile.path().join("providers")];
        let mut settings = Settings::default();
        settings.agent.model_catalog.connections = vec![
            ProviderConnection {
                id: "disabled".into(),
                kind: ProviderKind::OpenAiCompatible,
                base_url: "http://127.0.0.1:4321/v1".into(),
                enabled: false,
                ..ProviderConnection::default()
            },
            ProviderConnection {
                id: "manual".into(),
                kind: ProviderKind::OpenAiCompatible,
                base_url: "http://127.0.0.1:4322/v1".into(),
                ..ProviderConnection::default()
            },
        ];
        let tree = build_guide_tree(
            &settings,
            &Plugins::default(),
            &profile.path().join("plugins"),
            &dirs,
            "0.1.0",
            None,
            &BTreeMap::new(),
            100,
        );
        let disabled = tree.find("provider:disabled").unwrap();
        assert_eq!(disabled.status, GuideChapterStatus::Unavailable);
        assert_eq!(disabled.next_action, GuideActionKind::OpenSettings);
        let manual = tree.find("provider:manual").unwrap();
        assert_eq!(manual.next_action, GuideActionKind::DiscoverModels);
        // Generic adapter does not implement runtime context management in this build.
        assert!(tree.find("provider:manual:performance").is_none());
        assert!(tree.find("provider:manual:diagnostics").is_some());
        // Level filtering changes only detail, never chapter identity.
        assert!(
            tree.search("", ConfigLevel::Simple)
                .iter()
                .any(|node| node.id == "provider:manual")
        );
        assert!(
            tree.find("provider:manual:diagnostics")
                .unwrap()
                .visible_at(ConfigLevel::Advanced)
        );
        assert!(
            !tree
                .find("provider:manual:diagnostics")
                .unwrap()
                .visible_at(ConfigLevel::Simple)
        );
    }

    #[test]
    fn working_ollama_model_selection_offers_actions_without_network_or_changes() {
        let profile = tempfile::tempdir().unwrap();
        let dirs = vec![profile.path().join("providers")];
        let connection = ProviderConnection {
            id: "ollama-local".into(),
            kind: ProviderKind::Ollama,
            base_url: "http://127.0.0.1:11434".into(),
            manual_models: vec!["qwen-local".into()],
            ..ProviderConnection::default()
        };
        let mut settings = Settings::default();
        settings.agent.model_catalog = ModelCatalog {
            connections: vec![connection],
            models: vec![ModelProfile {
                id: "ollama-local:qwen-local".into(),
                connection_id: "ollama-local".into(),
                model_id: "qwen-local".into(),
                enabled: true,
                local: true,
                context_tokens: Some(4096),
                capabilities: [Capability::Text].into_iter().collect(),
                ..ModelProfile::default()
            }],
            ..ModelCatalog::default()
        };
        let before = settings.clone();
        let tree = build_guide_tree(
            &settings,
            &Plugins::default(),
            &profile.path().join("plugins"),
            &dirs,
            "0.1.0",
            None,
            &BTreeMap::new(),
            100,
        );
        let provider = tree.find("provider:ollama-local").expect("Ollama chapter");
        assert_eq!(provider.connection_id.as_deref(), Some("ollama-local"));
        assert_eq!(provider.status, GuideChapterStatus::NeedsAttention);
        assert_eq!(
            provider.status_key.as_deref(),
            Some("setup.chapter.reason.not_verified")
        );
        assert_eq!(provider.next_action, GuideActionKind::VerifyCapabilities);
        assert!(provider.operations.contains(&"generate".to_string()));
        assert!(tree.find("provider:ollama-local:models").is_some());
        assert!(tree.find("provider:ollama-local:context").is_some());
        assert!(tree.find("provider:ollama-local:diagnostics").is_some());
        assert_eq!(
            crate::configuration::revision(&settings),
            crate::configuration::revision(&before)
        );
    }
}
