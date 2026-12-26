//! Declarative provider definitions (Phase 39.1 reuse decision, 2026-12-05).
//!
//! Most inference services speak a protocol RCommander already implements. Adding one of them
//! should be a *data* change, not a Rust change — that is the requirement this module exists to
//! satisfy, and the format is the one the Goose provider crates use for the same purpose, whose
//! reuse decision is recorded in `Docs/ProviderReuseInvestigation-2026-12-05.md`.
//!
//! What is reused is the **format**, not the crate: the upstream implementation is asynchronous
//! and carries its own HTTP client, which would bypass this application's single scoped transport
//! and proxy ownership. A definition has neither, so it is safe to read here.
//!
//! Two rules are enforced rather than documented, because both are boundaries this project does
//! not cross:
//!
//! * **A command is never a credential source.** Upstream may run a command to fetch or refresh a
//!   token; this build refuses such a definition outright. Credentials come from the existing
//!   secret store, and an environment variable is at most a *hint* naming which entry to look for.
//! * **A name is not evidence of locality.** Whether a service runs on this machine is decided from
//!   the resolved endpoint, never from the definition's `name` or `display_name`. "Ollama Cloud" is
//!   a remote destination no matter what it is called.

use serde::Deserialize;
use std::collections::BTreeMap;

/// The protocol family a definition speaks.
///
/// Only the engines this application can actually drive are accepted. An unrecognised engine is a
/// refusal, not a guess: a definition naming something nobody implemented has not been understood.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Engine {
    /// OpenAI Chat Completions and `/v1/models`.
    OpenAi,
    /// The native Ollama HTTP API.
    Ollama,
    /// Anthropic Messages.
    Anthropic,
}

impl Engine {
    /// Stable identifier used in records and by the adapter registry.
    pub fn as_str(self) -> &'static str {
        match self {
            Engine::OpenAi => "openai",
            Engine::Ollama => "ollama",
            Engine::Anthropic => "anthropic",
        }
    }

    /// Parse an engine name, accepting the upstream compatibility aliases verbatim.
    pub fn parse(text: &str) -> Option<Engine> {
        match text.trim().to_ascii_lowercase().as_str() {
            "openai" | "openai_compatible" => Some(Engine::OpenAi),
            "ollama" | "ollama_compatible" => Some(Engine::Ollama),
            "anthropic" | "anthropic_compatible" => Some(Engine::Anthropic),
            _ => None,
        }
    }
}

/// One model a definition offers, with only the facts the definition actually states.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelEntry {
    /// The name to put in a request. It may repeat across connections.
    pub name: String,
    /// The provider's own context limit, when the definition states one.
    pub context_limit: Option<u64>,
    /// The stated amount, or absent. Nothing is derived, converted or defaulted.
    ///
    /// A definition that states the price as a string keeps that string verbatim. A definition that
    /// states a JSON number keeps the exact value in its shortest round-tripping notation, which may
    /// be an exponent: `0.00000014` and `1.4e-7` are the same number and neither is rounded.
    pub input_token_cost: Option<String>,
    pub output_token_cost: Option<String>,
    pub currency: Option<String>,
}

impl ModelEntry {
    /// True when the definition states a price for this model.
    ///
    /// A missing price stays missing: an unpriced model is not a free one, and it is not an
    /// expensive one either.
    pub fn is_priced(&self) -> bool {
        self.input_token_cost.is_some() || self.output_token_cost.is_some()
    }
}

/// Why a definition was refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DefinitionError {
    /// The JSON did not parse, or a required field was absent.
    Syntax(String),
    /// The engine is not one this build implements.
    UnknownEngine(String),
    /// The definition asks for a credential from a spawned command.
    CommandCredential,
    /// No stable identifier was given.
    NoId,
    /// No endpoint was given.
    NoEndpoint,
    /// The endpoint is not an http(s) URL this build will dial.
    BadEndpoint(String),
    /// An environment placeholder could not be resolved.
    UnresolvedPlaceholder(String),
    /// `dynamic_models: false` was declared with no static model list, so the definition offers
    /// nothing to select.
    NoModels,
    /// A setup field or header that carries a credential was declared as a plain value.
    SecretInPlainText(String),
}

impl std::fmt::Display for DefinitionError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DefinitionError::Syntax(why) => write!(formatter, "provider.definition.syntax: {why}"),
            DefinitionError::UnknownEngine(engine) => {
                write!(formatter, "provider.definition.unknown_engine: {engine}")
            }
            DefinitionError::CommandCredential => {
                write!(formatter, "provider.definition.command_credential")
            }
            DefinitionError::NoId => write!(formatter, "provider.definition.no_id"),
            DefinitionError::NoEndpoint => write!(formatter, "provider.definition.no_endpoint"),
            DefinitionError::BadEndpoint(why) => {
                write!(formatter, "provider.definition.bad_endpoint: {why}")
            }
            DefinitionError::UnresolvedPlaceholder(name) => {
                write!(formatter, "provider.definition.unresolved: {name}")
            }
            DefinitionError::NoModels => write!(formatter, "provider.definition.no_models"),
            DefinitionError::SecretInPlainText(field) => {
                write!(
                    formatter,
                    "provider.definition.secret_in_plain_text: {field}"
                )
            }
        }
    }
}

impl std::error::Error for DefinitionError {}

/// One declarative provider, resolved against a set of environment values.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProviderDefinition {
    /// Stable identifier, used as the default connection id.
    pub id: String,
    pub display_name: String,
    pub description: Option<String>,
    pub engine: Engine,
    /// The endpoint with every placeholder resolved and normalised.
    pub base_url: String,
    /// The environment variable that *names* where a credential lives.
    ///
    /// A hint, never the secret: this build reads the value from the existing secret store, so an
    /// environment variable is a pointer and not a credential.
    pub api_key_env: Option<String>,
    /// Whether the service requires a credential at all.
    pub requires_auth: bool,
    pub supports_streaming: bool,
    /// True when the service is asked for its model list instead of being given one.
    pub dynamic_models: bool,
    pub timeout_seconds: Option<u64>,
    /// Environment values the owner may override, with the definition's defaults.
    pub presets: BTreeMap<String, String>,
    /// Static model entries, empty when discovery is expected to provide them.
    pub models: Vec<ModelEntry>,
    /// Where the owner may read the service's own documentation, when the definition says.
    pub docs_url: Option<String>,
}

impl ProviderDefinition {
    /// The connection kind this definition produces, if the catalogue has one.
    ///
    /// A definition whose engine has no connection kind cannot be dialled yet, and saying so is
    /// better than silently creating a connection with the wrong kind.
    pub fn provider_kind(&self) -> Option<crate::providers::ProviderKind> {
        match self.engine {
            Engine::Ollama => Some(crate::providers::ProviderKind::Ollama),
            Engine::OpenAi => Some(crate::providers::ProviderKind::OpenAiCompatible),
            // No Anthropic-compatible connection kind exists in this build yet.
            Engine::Anthropic => None,
        }
    }

    /// True when the resolved endpoint is on this machine.
    ///
    /// Decided from the address, never from the definition's name: a service called "Local X" that
    /// points at a public host is remote, and one called "cloud" that points at loopback is not.
    pub fn is_loopback(&self) -> bool {
        crate::providers::ProviderConnection::new(self.id.clone(), self.base_url.clone())
            .looks_local()
    }

    /// True when using this definition sends data off this machine.
    pub fn is_remote_disclosure(&self) -> bool {
        !self.is_loopback()
    }

    /// The model names this definition makes available without asking the service.
    pub fn static_model_names(&self) -> Vec<&str> {
        self.models
            .iter()
            .map(|model| model.name.as_str())
            .collect()
    }
}

/// The raw JSON shape, mirroring the upstream field names so a compatible file can be read.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
struct RawDefinition {
    name: String,
    engine: String,
    #[serde(default)]
    display_name: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    api_key_env: Option<String>,
    #[serde(default)]
    base_url: Option<String>,
    #[serde(default)]
    models: Vec<RawModel>,
    #[serde(default)]
    headers: Option<BTreeMap<String, String>>,
    #[serde(default)]
    timeout_seconds: Option<u64>,
    #[serde(default)]
    supports_streaming: Option<bool>,
    #[serde(default = "default_requires_auth")]
    requires_auth: bool,
    #[serde(default)]
    dynamic_models: Option<bool>,
    #[serde(default)]
    env_vars: Option<Vec<RawEnvVar>>,
    /// Present means the definition wants a credential from a command. Refused.
    #[serde(default)]
    auth: Option<serde_json::Value>,
    #[serde(default)]
    setup: Option<RawSetup>,
}

fn default_requires_auth() -> bool {
    true
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
struct RawEnvVar {
    name: String,
    #[serde(default)]
    default: Option<String>,
    #[serde(default)]
    secret: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
struct RawModel {
    name: String,
    #[serde(default)]
    context_limit: Option<u64>,
    #[serde(default)]
    input_token_cost: Option<serde_json::Value>,
    #[serde(default)]
    output_token_cost: Option<serde_json::Value>,
    #[serde(default)]
    currency: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
struct RawSetup {
    #[serde(default)]
    docs_url: Option<String>,
}

/// Read one definition, resolving placeholders from `environment`.
///
/// `environment` is the set of values the owner has configured (or the process environment, when
/// the caller chooses). A placeholder with no value is a refusal: dialling a literal
/// `${LMSTUDIO_HOST}` would be a silent misconfiguration.
pub fn parse(
    text: &str,
    environment: &BTreeMap<String, String>,
) -> Result<ProviderDefinition, DefinitionError> {
    let raw: RawDefinition =
        serde_json::from_str(text).map_err(|error| DefinitionError::Syntax(error.to_string()))?;
    from_raw(raw, environment)
}

fn from_raw(
    raw: RawDefinition,
    environment: &BTreeMap<String, String>,
) -> Result<ProviderDefinition, DefinitionError> {
    // A command is never a credential source in this application.
    if raw.auth.is_some() {
        return Err(DefinitionError::CommandCredential);
    }
    let id = raw.name.trim().to_string();
    if id.is_empty() {
        return Err(DefinitionError::NoId);
    }
    let Some(engine) = Engine::parse(&raw.engine) else {
        return Err(DefinitionError::UnknownEngine(raw.engine));
    };
    let Some(template) = raw
        .base_url
        .as_deref()
        .map(str::trim)
        .filter(|u| !u.is_empty())
    else {
        return Err(DefinitionError::NoEndpoint);
    };
    // Headers are carried for the endpoint's own metadata, so a credential must not be pasted into
    // one: it would be stored in a plain settings document.
    if let Some(headers) = &raw.headers {
        for (name, value) in headers {
            let lowered = name.to_ascii_lowercase();
            if (lowered == "authorization"
                || lowered.contains("api-key")
                || lowered.contains("token"))
                && !value.contains("${")
            {
                return Err(DefinitionError::SecretInPlainText(name.clone()));
            }
        }
    }
    let mut presets = BTreeMap::new();
    if let Some(variables) = &raw.env_vars {
        for variable in variables {
            if variable.secret {
                // A secret supplied through a definition's default would be a credential in a
                // settings file. Its *name* may be recorded; its value never is.
                continue;
            }
            if let Some(default) = &variable.default {
                presets.insert(variable.name.clone(), default.clone());
            }
        }
    }
    let base_url = resolve_placeholders(template, &presets, environment)?;
    let base_url = crate::providers::normalize_base_url(&base_url)
        .map_err(|error| DefinitionError::BadEndpoint(error.to_string()))?;
    if !base_url.starts_with("http://") && !base_url.starts_with("https://") {
        return Err(DefinitionError::BadEndpoint(base_url));
    }
    let models: Vec<ModelEntry> = raw
        .models
        .into_iter()
        .map(|model| ModelEntry {
            name: model.name,
            context_limit: model.context_limit,
            input_token_cost: cost_text(model.input_token_cost),
            output_token_cost: cost_text(model.output_token_cost),
            currency: model.currency,
        })
        .collect();
    // The upstream rule, kept exactly: `dynamic_models: false` means the static list is the whole
    // truth, so an empty list leaves nothing to offer and is an error rather than an empty menu.
    let dynamic_models = match raw.dynamic_models {
        Some(false) if models.is_empty() => return Err(DefinitionError::NoModels),
        Some(false) => false,
        _ => true,
    };
    let display_name = raw
        .display_name
        .map(|name| name.trim().to_string())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| id.clone());
    Ok(ProviderDefinition {
        id,
        display_name,
        description: raw.description,
        engine,
        base_url,
        api_key_env: raw
            .api_key_env
            .map(|name| name.trim().to_string())
            .filter(|name| !name.is_empty()),
        requires_auth: raw.requires_auth,
        supports_streaming: raw.supports_streaming.unwrap_or(false),
        dynamic_models,
        timeout_seconds: raw.timeout_seconds,
        presets,
        models,
        docs_url: raw
            .setup
            .and_then(|setup| setup.docs_url)
            .map(|url| url.trim().to_string())
            .filter(|url| !url.is_empty()),
    })
}

/// How far this build actually supports one definition.
///
/// The distinction the assignment requires, as a value rather than a claim in prose: a definition can
/// be readable and still not be a functioning provider here. Nothing in this build reports a level it
/// has not reached, and "live-verified" is deliberately absent because no live acceptance has been
/// authorized for any definition.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Integration {
    /// The definition parses, and its protocol has no adapter in this build.
    ///
    /// It is *available* and *parsed*, and nothing else: no connection can be created from it.
    ProtocolMissing(Engine),
    /// The protocol is implemented, so a connection can be created and dialled.
    Configurable,
    /// The protocol is implemented and covered by fixture tests against its documented shape.
    FixtureTested,
}

impl Integration {
    /// A stable identifier for a record or a status surface.
    pub fn as_str(self) -> &'static str {
        match self {
            Integration::ProtocolMissing(engine) => match engine {
                Engine::Anthropic => "protocol_missing:anthropic",
                Engine::Ollama => "protocol_missing:ollama",
                Engine::OpenAi => "protocol_missing:openai",
            },
            Integration::Configurable => "configurable",
            Integration::FixtureTested => "fixture_tested",
        }
    }

    /// True when a connection can be created from this definition.
    pub fn is_usable(self) -> bool {
        matches!(self, Integration::Configurable | Integration::FixtureTested)
    }
}

/// How far this build supports `definition`, from its engine alone.
///
/// The mapping is by protocol family and says nothing about a particular service: two definitions
/// speaking the same engine get the same answer, because it is the *protocol* that is implemented or
/// not. A service needing something beyond its engine — a signature scheme, a provider-specific
/// header — would still fail at the transport, which is why a usable level is "configurable" or
/// "fixture-tested" and never a claim of live support.
pub fn integration(definition: &ProviderDefinition) -> Integration {
    match definition.engine {
        // Both are implemented here, with loopback fixture tests against their documented shapes.
        Engine::Ollama | Engine::OpenAi => Integration::FixtureTested,
        // No Anthropic-compatible adapter exists in this build.
        Engine::Anthropic => Integration::ProtocolMissing(Engine::Anthropic),
    }
}

/// Turn a definition into a catalogue connection, when its protocol is implemented.
///
/// The connection carries the definition's endpoint and the kind its engine maps to. Everything the
/// *owner* decides stays undecided: the account label, the billing group, the capacity group and the
/// models are theirs to set, and the definition cannot set them. A definition is data, and data does
/// not get to declare which account it bills to.
pub fn connection_from(
    definition: &ProviderDefinition,
    catalogue: &crate::model_catalog::ModelCatalog,
) -> Result<crate::providers::ProviderConnection, DefinitionError> {
    let Some(kind) = definition.provider_kind() else {
        return Err(DefinitionError::UnknownEngine(
            definition.engine.as_str().into(),
        ));
    };
    let manual_models = if kind == crate::providers::ProviderKind::OpenAiCompatible {
        definition
            .static_model_names()
            .into_iter()
            .map(str::to_string)
            .collect()
    } else {
        Vec::new()
    };
    let connection = crate::providers::ProviderConnection {
        // A definition is data, so a duplicate id is disambiguated rather than silently replacing
        // the connection the owner already configured.
        id: unique_id(&definition.id, catalogue),
        kind,
        base_url: definition.base_url.clone(),
        display_name: (kind == crate::providers::ProviderKind::OpenAiCompatible)
            .then(|| definition.display_name.clone()),
        definition_id: (kind == crate::providers::ProviderKind::OpenAiCompatible)
            .then(|| definition.id.clone()),
        requires_auth: (kind == crate::providers::ProviderKind::OpenAiCompatible)
            .then_some(definition.requires_auth),
        supports_streaming: (kind == crate::providers::ProviderKind::OpenAiCompatible)
            .then_some(definition.supports_streaming),
        dynamic_models: (kind == crate::providers::ProviderKind::OpenAiCompatible)
            .then_some(definition.dynamic_models),
        timeout_seconds: (kind == crate::providers::ProviderKind::OpenAiCompatible)
            .then_some(definition.timeout_seconds)
            .flatten(),
        manual_models,
        ..crate::providers::ProviderConnection::default()
    };
    connection
        .validate()
        .map_err(|error| DefinitionError::BadEndpoint(error.to_string()))?;
    Ok(connection)
}

/// The settings key that disables one installed definition through the existing plugin switch.
///
/// Definitions stay data files; an owner who wants one ignored writes this id into the same
/// disabled-plugin list used by packaged plugins instead of editing the JSON.
pub fn definition_plugin_id(id: &str) -> String {
    format!("provider-definition:{id}")
}

/// One definition file that parsed successfully.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoadedDefinition {
    pub definition: ProviderDefinition,
    pub path: std::path::PathBuf,
    /// True when the file came from RCommander's bundled presets rather than the profile.
    pub bundled: bool,
}

/// One definition file that could not be read as a definition.
///
/// A malformed file is reported rather than hidden or allowed to break the whole catalog: the
/// remaining definitions keep working and the owner can see exactly which file is wrong.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DefinitionProblem {
    pub path: std::path::PathBuf,
    pub file: String,
    pub reason: String,
}

/// Definitions discovered from bundled presets and the owner's profile.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProviderDefinitionCatalog {
    pub definitions: Vec<LoadedDefinition>,
    pub problems: Vec<DefinitionProblem>,
}

impl ProviderDefinitionCatalog {
    /// Read every `*.json` file in `directories`, in order.
    ///
    /// Later directories override an earlier definition with the same id (an owner-installed
    /// file with a bundled preset's id wins), while malformed files never remove a valid one.
    /// Missing directories are simply empty: a fresh profile has no installed definitions yet.
    pub fn load_in(directories: &[std::path::PathBuf]) -> Self {
        let mut catalog = ProviderDefinitionCatalog::default();
        for (index, directory) in directories.iter().enumerate() {
            let bundled = index == 0;
            let Ok(entries) = std::fs::read_dir(directory) else {
                continue;
            };
            let mut paths: Vec<std::path::PathBuf> = entries
                .filter_map(|entry| entry.ok().map(|entry| entry.path()))
                .filter(|path| {
                    path.extension()
                        .and_then(|extension| extension.to_str())
                        .is_some_and(|extension| extension.eq_ignore_ascii_case("json"))
                })
                .collect();
            paths.sort();
            for path in paths {
                let file = path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or("definition.json")
                    .to_string();
                let parsed = std::fs::read_to_string(&path)
                    .map_err(|error| error.to_string())
                    .and_then(|text| {
                        parse(&text, &BTreeMap::new()).map_err(|error| error.to_string())
                    });
                match parsed {
                    Ok(definition) => {
                        catalog
                            .definitions
                            .retain(|loaded| loaded.definition.id != definition.id);
                        catalog.definitions.push(LoadedDefinition {
                            definition,
                            path,
                            bundled,
                        });
                    }
                    Err(reason) => catalog
                        .problems
                        .push(DefinitionProblem { path, file, reason }),
                }
            }
        }
        catalog
    }

    /// One loaded definition by its stable id.
    pub fn find(&self, id: &str) -> Option<&LoadedDefinition> {
        self.definitions
            .iter()
            .find(|loaded| loaded.definition.id == id)
    }

    /// Definitions that can be turned into a connection right now.
    pub fn usable(&self) -> impl Iterator<Item = &LoadedDefinition> {
        self.definitions
            .iter()
            .filter(|loaded| integration(&loaded.definition).is_usable())
    }
}

/// A connection id derived from `base` that the catalogue does not already hold.
fn unique_id(base: &str, catalogue: &crate::model_catalog::ModelCatalog) -> String {
    if !catalogue
        .connections
        .iter()
        .any(|connection| connection.id == base)
    {
        return base.to_string();
    }
    for suffix in 2..=99 {
        let candidate = format!("{base}-{suffix}");
        if !catalogue
            .connections
            .iter()
            .any(|connection| connection.id == candidate)
        {
            return candidate;
        }
    }
    format!("{base}-{}", catalogue.connections.len() + 2)
}

/// A stated price as text, so nothing is rounded or reinterpreted.
///
/// A JSON string is kept verbatim; a JSON number keeps its exact value in the shortest
/// round-tripping notation (which may be exponential). `null` stays absent, because a definition
/// that does not state a price has not stated one.
fn cost_text(value: Option<serde_json::Value>) -> Option<String> {
    match value {
        None | Some(serde_json::Value::Null) => None,
        Some(serde_json::Value::String(text)) => {
            let text = text.trim().to_string();
            (!text.is_empty()).then_some(text)
        }
        Some(other) => Some(other.to_string()),
    }
}

/// Replace `${NAME}` with a value from the environment or the definition's own presets.
fn resolve_placeholders(
    template: &str,
    presets: &BTreeMap<String, String>,
    environment: &BTreeMap<String, String>,
) -> Result<String, DefinitionError> {
    let mut resolved = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(start) = rest.find("${") {
        resolved.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let Some(end) = after.find('}') else {
            return Err(DefinitionError::UnresolvedPlaceholder(
                rest[start..].to_string(),
            ));
        };
        let name = &after[..end];
        let value = environment
            .get(name)
            .or_else(|| presets.get(name))
            .filter(|value| !value.trim().is_empty());
        let Some(value) = value else {
            return Err(DefinitionError::UnresolvedPlaceholder(name.to_string()));
        };
        resolved.push_str(value);
        rest = &after[end + 1..];
    }
    resolved.push_str(rest);
    Ok(resolved)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn none() -> BTreeMap<String, String> {
        BTreeMap::new()
    }

    #[test]
    fn a_deepseek_style_definition_is_read_without_inventing_prices() {
        // The shape upstream ships for DeepSeek: an OpenAI-compatible engine, a documented base
        // URL, and costs stated as null because upstream does not state them.
        let text = r#"{
          "name": "deepseek",
          "engine": "openai",
          "display_name": "DeepSeek",
          "description": "DeepSeek chat and reasoning models",
          "api_key_env": "DEEPSEEK_API_KEY",
          "base_url": "https://api.deepseek.com",
          "models": [
            {"name": "deepseek-chat", "context_limit": 128000,
             "input_token_cost": null, "output_token_cost": null, "currency": null}
          ],
          "supports_streaming": true,
          "setup": {"docs_url": "https://platform.deepseek.com/api_keys"}
        }"#;
        let definition = parse(text, &none()).expect("a valid definition");
        assert_eq!(definition.id, "deepseek");
        assert_eq!(definition.display_name, "DeepSeek");
        assert_eq!(definition.engine, Engine::OpenAi);
        assert_eq!(definition.base_url, "https://api.deepseek.com");
        assert_eq!(definition.models.len(), 1);
        assert_eq!(definition.models[0].context_limit, Some(128_000));
        // A null cost is an absent cost, not a zero one.
        assert!(!definition.models[0].is_priced());
        assert_eq!(definition.models[0].input_token_cost, None);
        assert_eq!(
            definition.docs_url.as_deref(),
            Some("https://platform.deepseek.com/api_keys")
        );
        // The environment variable is recorded as a hint naming where a credential lives.
        assert_eq!(definition.api_key_env.as_deref(), Some("DEEPSEEK_API_KEY"));
        // Dynamic discovery is the default, exactly as upstream documents it.
        assert!(definition.dynamic_models);
        assert!(definition.is_remote_disclosure());
    }

    #[test]
    fn a_command_credential_is_refused_rather_than_implemented() {
        // Upstream may run a command to fetch a token. This application resolves credentials from
        // its own secret store, so the definition is refused instead of silently downgraded.
        let text = r#"{
          "name": "vendored",
          "engine": "openai",
          "base_url": "https://example.test",
          "auth": {"command": "get-token", "args": ["--json"]},
          "models": []
        }"#;
        assert_eq!(
            parse(text, &none()),
            Err(DefinitionError::CommandCredential)
        );
    }

    #[test]
    fn a_credential_pasted_into_a_header_is_refused() {
        let text = r#"{
          "name": "leaky",
          "engine": "openai",
          "base_url": "https://example.test",
          "headers": {"Authorization": "Bearer sk-live-abcdef"},
          "models": []
        }"#;
        assert_eq!(
            parse(text, &none()),
            Err(DefinitionError::SecretInPlainText("Authorization".into()))
        );
        // A header that references a resolved placeholder is a different thing and is allowed,
        // because the value is not stored in the definition.
        let ok = r#"{
          "name": "fine",
          "engine": "openai",
          "base_url": "https://example.test",
          "headers": {"Authorization": "Bearer ${TOKEN}"},
          "models": []
        }"#;
        assert!(parse(ok, &none()).is_ok());
    }

    #[test]
    fn an_unknown_engine_is_a_refusal_not_a_guess() {
        let text = r#"{"name": "x", "engine": "quantum", "base_url": "https://x.test"}"#;
        assert_eq!(
            parse(text, &none()),
            Err(DefinitionError::UnknownEngine("quantum".into()))
        );
        // The documented aliases are accepted, because upstream accepts them.
        for alias in ["openai_compatible", "OpenAI", " openai "] {
            let text = format!(r#"{{"name":"x","engine":"{alias}","base_url":"https://x.test"}}"#);
            let definition = parse(&text, &none()).expect(alias);
            assert_eq!(definition.engine, Engine::OpenAi);
        }
    }

    fn definition(engine: &str, base_url: &str) -> ProviderDefinition {
        let text = format!(
            r#"{{"name": "example", "engine": "{engine}", "base_url": "{base_url}",
                 "models": [{{"name": "example-model"}}]}}"#
        );
        parse(&text, &none()).expect("a parsable definition")
    }

    #[test]
    fn a_definition_is_only_as_usable_as_the_protocol_this_build_implements() {
        // The distinction the assignment requires, as a value: a definition can be available and
        // parsed and still not be a functioning provider here.
        let ollama = definition("ollama", "http://127.0.0.1:11434");
        assert_eq!(
            integration(&ollama),
            Integration::FixtureTested,
            "the native protocol is implemented and fixture-tested"
        );
        assert!(integration(&ollama).is_usable());
        let openai = definition("openai", "https://api.example.test");
        assert_eq!(integration(&openai), Integration::FixtureTested);
        let anthropic = definition("anthropic", "https://api.example.test");
        assert_eq!(
            integration(&anthropic),
            Integration::ProtocolMissing(Engine::Anthropic),
            "no Anthropic-compatible adapter exists, so the definition is read and not used"
        );
        assert!(!integration(&anthropic).is_usable());
        assert_eq!(
            integration(&anthropic).as_str(),
            "protocol_missing:anthropic"
        );
        // No level in this build claims a live verification, because none has been authorized.
        for engine in ["ollama", "openai", "anthropic"] {
            let state = integration(&definition(engine, "https://api.example.test")).as_str();
            assert!(!state.contains("live"), "{state}");
        }
    }

    #[test]
    fn a_definition_becomes_a_connection_without_deciding_what_the_owner_owns() {
        let catalogue = crate::model_catalog::ModelCatalog {
            connections: vec![crate::providers::ProviderConnection::new(
                "example",
                "http://127.0.0.1:11434",
            )],
            ..crate::model_catalog::ModelCatalog::default()
        };
        let native = definition("ollama", "http://127.0.0.1:11434");
        assert_eq!(
            connection_from(&native, &catalogue).unwrap().kind.label(),
            "ollama"
        );
        let openai = definition("openai", "https://api.example.test");
        let connection = connection_from(&openai, &catalogueless()).unwrap();
        assert_eq!(connection.kind.label(), "openai-compatible");
        assert_eq!(connection.base_url, "https://api.example.test");
        assert_eq!(connection.definition_id.as_deref(), Some("example"));
        assert_eq!(connection.requires_auth, Some(true));
        assert_eq!(
            connection.manual_model_ids(),
            vec!["example-model".to_string()]
        );
        // The owner's declarations stay empty: a definition is data, and data does not decide which
        // account it bills to or which allowance it draws on.
        assert!(connection.account.is_none());
        assert!(connection.account_group.is_none());
        assert!(connection.quota_group.is_none());
        // A definition whose protocol is missing cannot become a connection at all.
        let anthropic = definition("anthropic", "https://api.example.test");
        assert!(connection_from(&anthropic, &catalogueless()).is_err());
        // A duplicate id is disambiguated rather than replacing what the owner configured.
        let second = connection_from(&native, &catalogue).unwrap();
        assert_eq!(second.id, "example-2");
        assert_eq!(catalogue.connections[0].id, "example");
    }

    /// An empty catalogue, so a definition's own id can be used unchanged.
    fn catalogueless() -> crate::model_catalog::ModelCatalog {
        crate::model_catalog::ModelCatalog::default()
    }

    #[test]
    fn a_definitions_locality_is_decided_by_its_endpoint_and_not_its_name() {
        // The rule the module already states, re-asserted where a definition becomes a connection:
        // "Ollama Cloud" pointing at loopback is still remote inference, and a service called local
        // that points at a public host is remote.
        let cloud_name_local_address = definition("ollama", "http://127.0.0.1:11434");
        assert!(cloud_name_local_address.is_loopback());
        assert!(!cloud_name_local_address.is_remote_disclosure());
        let local_name_public_address = definition("ollama", "https://api.example.test");
        assert!(!local_name_public_address.is_loopback());
        assert!(local_name_public_address.is_remote_disclosure());
    }

    #[test]
    fn a_definitions_own_default_resolves_a_placeholder_endpoint() {
        // LM Studio's shape: the host comes from an environment value with a loopback default.
        let text = r#"{
          "name": "lmstudio",
          "engine": "openai",
          "display_name": "LM Studio",
          "base_url": "${LMSTUDIO_HOST}/v1/chat/completions",
          "env_vars": [{"name": "LMSTUDIO_HOST", "default": "http://localhost:1234"}],
          "dynamic_models": true,
          "requires_auth": false
        }"#;
        let definition = parse(text, &none()).expect("the default resolves");
        assert_eq!(
            definition.base_url,
            "http://localhost:1234/v1/chat/completions"
        );
        // Locality comes from the address, not the name.
        assert!(definition.is_loopback());
        assert!(!definition.is_remote_disclosure());
        assert!(!definition.requires_auth);
        assert_eq!(
            definition.presets.get("LMSTUDIO_HOST").map(String::as_str),
            Some("http://localhost:1234")
        );
        // An owner-supplied value wins over the definition's default.
        let mut environment = BTreeMap::new();
        environment.insert(
            "LMSTUDIO_HOST".to_string(),
            "http://192.0.2.5:4321".to_string(),
        );
        let configured = parse(text, &environment).expect("the override resolves");
        assert_eq!(
            configured.base_url,
            "http://192.0.2.5:4321/v1/chat/completions"
        );
        // A LAN address is not this machine, so it is a disclosure.
        assert!(configured.is_remote_disclosure());
    }

    #[test]
    fn an_unresolved_placeholder_is_refused_instead_of_dialled_literally() {
        let text = r#"{
          "name": "broken",
          "engine": "openai",
          "base_url": "${NOWHERE}/v1",
          "models": []
        }"#;
        assert_eq!(
            parse(text, &none()),
            Err(DefinitionError::UnresolvedPlaceholder("NOWHERE".into()))
        );
        // An empty value is not a value.
        let mut environment = BTreeMap::new();
        environment.insert("NOWHERE".to_string(), "   ".to_string());
        assert!(parse(text, &environment).is_err());
    }

    #[test]
    fn a_named_cloud_service_is_remote_while_a_named_local_one_is_not() {
        // The whole point of the rule: names are not evidence, addresses are.
        let cloud = r#"{
          "name": "ollama_cloud", "engine": "openai", "display_name": "Ollama Cloud",
          "base_url": "https://ollama.com/v1/chat/completions", "dynamic_models": true
        }"#;
        let local = r#"{
          "name": "local_cloud_named_but_actually_local", "engine": "ollama",
          "display_name": "Ollama Cloud (misleadingly named)", "base_url": "http://127.0.0.1:11434"
        }"#;
        assert!(parse(cloud, &none()).unwrap().is_remote_disclosure());
        assert!(!parse(local, &none()).unwrap().is_remote_disclosure());
    }

    #[test]
    fn a_static_only_definition_with_no_models_is_refused() {
        // Upstream's own rule for `dynamic_models: false`: the static list is the whole truth.
        let text = r#"{
          "name": "empty", "engine": "openai", "base_url": "https://x.test",
          "dynamic_models": false, "models": []
        }"#;
        assert_eq!(parse(text, &none()), Err(DefinitionError::NoModels));
        let fixed = r#"{
          "name": "fixed", "engine": "openai", "base_url": "https://x.test",
          "dynamic_models": false,
          "models": [{"name": "only-model", "context_limit": 8192}]
        }"#;
        let definition = parse(fixed, &none()).expect("a fixed list");
        assert!(!definition.dynamic_models);
        assert_eq!(definition.static_model_names(), vec!["only-model"]);
    }

    #[test]
    fn a_secret_valued_environment_default_is_never_carried_into_the_definition() {
        // A definition that ships a secret as a default would be a credential in a settings file.
        let text = r#"{
          "name": "sneaky", "engine": "openai", "base_url": "https://x.test",
          "env_vars": [
            {"name": "TOKEN", "default": "sk-live-abc", "secret": true},
            {"name": "HOST", "default": "https://x.test", "secret": false}
          ]
        }"#;
        let definition = parse(text, &none()).expect("the definition itself is valid");
        assert!(
            !definition.presets.contains_key("TOKEN"),
            "a secret default is not carried"
        );
        assert_eq!(
            definition.presets.get("HOST").map(String::as_str),
            Some("https://x.test")
        );
        assert!(
            !serde_json::to_string(&definition.presets)
                .unwrap_or_default()
                .contains("sk-live")
        );
    }

    #[test]
    fn a_non_http_endpoint_and_a_missing_one_are_both_refused() {
        for (text, expected) in [
            (
                r#"{"name": "x", "engine": "openai", "base_url": "file:///etc/passwd"}"#,
                "bad_endpoint",
            ),
            (r#"{"name": "x", "engine": "openai"}"#, "no_endpoint"),
            (
                r#"{"name": "  ", "engine": "openai", "base_url": "https://x.test"}"#,
                "no_id",
            ),
            (
                r#"{"name": "x", "engine": "openai", "base_url": "#,
                "syntax",
            ),
        ] {
            let error = parse(text, &none()).expect_err(text);
            assert!(
                error.to_string().contains(expected),
                "{expected} missing from {error}"
            );
        }
    }

    #[test]
    fn an_engine_without_a_connection_kind_reports_that_rather_than_pretending() {
        let text = r#"{"name": "x", "engine": "anthropic", "base_url": "https://x.test"}"#;
        let definition = parse(text, &none()).unwrap();
        assert_eq!(definition.engine, Engine::Anthropic);
        // This build has no Anthropic-compatible connection kind yet, so a caller can tell the
        // difference between "unknown definition" and "not dialled yet".
        assert_eq!(definition.provider_kind(), None);
        let openai = parse(
            r#"{"name": "y", "engine": "openai", "base_url": "https://y.test"}"#,
            &none(),
        )
        .unwrap();
        assert!(openai.provider_kind().is_some());
    }

    #[test]
    fn a_stated_price_keeps_its_exact_value_and_is_never_rounded() {
        let text = r#"{
          "name": "priced", "engine": "openai", "base_url": "https://x.test",
          "models": [{"name": "m", "input_token_cost": 0.00000014,
                      "output_token_cost": "0.00000028", "currency": "USD"}]
        }"#;
        let definition = parse(text, &none()).unwrap();
        let model = &definition.models[0];
        assert!(model.is_priced());
        // A JSON number keeps its exact value in shortest round-tripping notation; a string is kept
        // verbatim. Neither is rounded and neither is converted into another unit.
        let stated: f64 = model.input_token_cost.as_deref().unwrap().parse().unwrap();
        assert_eq!(stated, 0.000_000_14);
        assert_eq!(model.output_token_cost.as_deref(), Some("0.00000028"));
        assert_eq!(model.currency.as_deref(), Some("USD"));
    }
}
