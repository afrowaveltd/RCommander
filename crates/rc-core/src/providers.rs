//! Provider connections, model discovery provenance and resolution (Phase 16.20, third slice).
//!
//! The catalogue says *which* models the owner configured; this module says *how to reach* one of
//! them, and where its metadata came from. Three jobs, all headless and offline:
//!
//! * [`ProviderConnection`] — a configured way to reach a model server, keyed by a stable id that
//!   the catalogue, the quota ledger and the credential wallet all refer to. It never holds a
//!   secret: a password or token lives in the wallet under the same id.
//! * [`resolve`] — the link the catalogue was missing: a model id becomes a connection, a dialable
//!   base URL and the provider-side model name, or a refusal that says why not.
//! * [`observe`] — discovery. What a provider advertises is recorded as *evidence* next to the
//!   owner's decisions, never on top of them: a newly discovered model arrives **switched off**,
//!   a provider's price, locality or quota is never invented, and a capability name nobody
//!   recognises is kept verbatim instead of being guessed at.
//!
//! What is deliberately *not* here: any network call (the caller lists models through `rc-llm` and
//! hands the result in), any secret (the wallet owns those), and any transport. `rc-llm` still
//! implements plain HTTP on the loopback interface only, so a `https` base URL is refused with
//! that reason rather than accepted and then failing at connect time.

use crate::model_catalog::{Capability, ModelCatalog, ModelProfile};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::num::NonZeroU64;

/// A provider family the runtime can actually talk to.
///
/// The list is deliberately short: it names what ships with an adapter, not what the owner might
/// own. A second kind arrives with its adapter, so a configured connection never claims more than
/// the code can do.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderKind {
    /// Ollama over plain HTTP (the loopback interface by default).
    #[default]
    Ollama,
    /// Optional Strata inference through Chat Completions.
    Strata,
    /// A supervised local llama.cpp server serving GGUF files directly from the
    /// approved model library. It speaks OpenAI-compatible Chat Completions on
    /// loopback and is launched and unloaded by RCommander.
    LlamaCpp,
    /// DeepSeek's own API, over its documented Chat Completions protocol.
    ///
    /// A separate connection kind rather than "Strata pointing at another URL": the endpoint, the
    /// credential, the discovery metadata, the balance endpoint and the account are all DeepSeek's,
    /// and a connection that shares a protocol is not the same provider.
    DeepSeek,
    /// Ollama's hosted cloud, which speaks the same native protocol as a local server.
    ///
    /// A separate connection kind from [`ProviderKind::Ollama`] even though the paths are the same:
    /// the endpoint is a hosted service, the request carries a credential, the account and the
    /// allowance are the service's, and the two must be configurable, routable and priced
    /// independently. A local server that forwards a `-cloud` model is neither of these.
    OllamaCloud,
    /// LocalMaxxer's native `lmx-engine` process over its framed stdin/stdout IPC.
    ///
    /// This provider has no HTTP URL: its identity is the owner-approved engine executable
    /// and the model directory, kept in dedicated fields instead of pretending to be a URL.
    LocalMaxxer,
    /// Generic OpenAI-compatible Chat Completions (`/v1/models`, `/v1/chat/completions`).
    ///
    /// The protocol family is implemented once; a declarative provider definition, a
    /// built-in preset or an owner-entered base URL turns it into a configured connection.
    /// `definition_id` on the connection records which definition created it, if any.
    OpenAiCompatible,
}

/// What a provider kind can be asked to do about its models.
///
/// Separate from inference capability on purpose: a provider that can serve a model perfectly well may
/// have no way to install one, and a management surface must show the difference. `storage` means the
/// engine documents a configurable model store — which on a remote engine the client cannot inspect, and
/// which the surface therefore reports as unknown rather than guessing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ModelManagement {
    /// The provider lists its models through a documented interface.
    pub discover: bool,
    /// A model can be downloaded and installed through a documented interface.
    pub install: bool,
    /// An installed model can be removed through a documented interface.
    pub remove: bool,
    /// An installed model can be updated through a documented interface.
    pub update: bool,
    /// The engine documents a configurable model store, with which disk facts can be associated.
    pub storage: bool,
}

impl ModelManagement {
    /// A kind that implements no model management at all.
    pub fn none() -> Self {
        Self::default()
    }

    /// True when nothing at all is offered, so a surface draws no management section.
    pub fn is_empty(&self) -> bool {
        !self.discover && !self.install && !self.remove && !self.update && !self.storage
    }
}

impl ProviderKind {
    /// The label used in settings, the docs and the status line.
    pub fn label(self) -> &'static str {
        match self {
            ProviderKind::Ollama => "ollama",
            ProviderKind::Strata => "strata",
            ProviderKind::LlamaCpp => "llama-cpp",
            ProviderKind::DeepSeek => "deepseek",
            ProviderKind::OllamaCloud => "ollama-cloud",
            ProviderKind::LocalMaxxer => "localmaxxer",
            ProviderKind::OpenAiCompatible => "openai-compatible",
        }
    }

    pub const fn default_url(self) -> &'static str {
        match self {
            Self::Ollama => "http://127.0.0.1:11434",
            Self::Strata => "http://127.0.0.1:8080",
            Self::LlamaCpp => "http://127.0.0.1:8080",
            // The documented server address; the API is reached over HTTPS only.
            Self::DeepSeek => "https://api.deepseek.com",
            // The documented direct cloud endpoint; a local server is a different connection kind.
            Self::OllamaCloud => "https://ollama.com",
            // Native executable provider: it has no URL; the executable field is its endpoint.
            Self::LocalMaxxer => "",
            // Common local OpenAI-compatible server default (llama.cpp server, LocalAI).
            Self::OpenAiCompatible => "http://127.0.0.1:8080/v1",
        }
    }

    /// True when this kind's own protocol serves an installation on this machine.
    ///
    /// This is a *protocol* fact, not a claim about a particular address: the native Ollama API and
    /// Strata's Chat Completions endpoint both report and serve weights the machine already holds, so a
    /// loopback endpoint of one of these kinds is evidence of on-device inference. A provider that
    /// merely shares a protocol — an OpenAI-compatible endpoint that forwards elsewhere — is not
    /// covered by this and stays [`crate::locality::Locality::Unknown`] until it proves otherwise.
    pub fn serves_local_inference(self) -> bool {
        matches!(
            self,
            ProviderKind::Ollama
                | ProviderKind::Strata
                | ProviderKind::LlamaCpp
                | ProviderKind::LocalMaxxer
        )
        // `OpenAiCompatible` deliberately stays out: a loopback OpenAI-compatible socket may
        // forward to a cloud model, so a bare loopback address is not proof of local inference.
    }

    /// Which model-management operations this provider kind actually implements.
    ///
    /// The capability contract for Phase 39.4, and the *only* place that decides it: a management view
    /// asks here, so an operation this build has not implemented cannot grow a control. Each answer is
    /// backed by an adapter — a `true` with no implementation would be a lie a user discovers by pressing
    /// a button.
    pub fn model_management(self) -> ModelManagement {
        match self {
            // The reference implementation: listing, installation, removal, update as a verified
            // replacement of the same identifier, and a documented model store.
            ProviderKind::Ollama => ModelManagement {
                discover: true,
                install: true,
                remove: true,
                // Update is a pull of the same identifier, verified by the revision the provider reports:
                // the same machinery the installation uses, which is why it is declared here.
                update: true,
                storage: true,
            },
            // Strata serves inference and lists its own models; it documents no installation interface,
            // and this build implements none for it.
            ProviderKind::Strata => ModelManagement {
                discover: true,
                install: false,
                remove: false,
                update: false,
                storage: false,
            },
            // The llama.cpp server lists the model it currently serves; model
            // lifecycle is owned by the supervised runtime binding, not by a
            // remote management API.
            ProviderKind::LlamaCpp => ModelManagement {
                discover: true,
                install: false,
                remove: false,
                update: false,
                storage: false,
            },
            // A hosted service manages its own catalogue. Nothing here can install, remove or inspect the
            // provider's storage, and pretending otherwise would invite a user to try.
            ProviderKind::LocalMaxxer => ModelManagement {
                // The engine lists its downloaded models; RCommander does not install or remove
                // LocalMaxxer's own model store.
                discover: true,
                install: false,
                remove: false,
                update: false,
                storage: false,
            },
            ProviderKind::DeepSeek | ProviderKind::OllamaCloud | ProviderKind::OpenAiCompatible => {
                ModelManagement {
                    discover: true,
                    ..ModelManagement::none()
                }
            }
        }
    }

    /// Compare model identities using the selected provider's default-tag semantics.
    pub fn matches_model_id(self, configured: &str, observed: &str) -> bool {
        match self {
            Self::Ollama => {
                configured.strip_suffix(":latest").unwrap_or(configured)
                    == observed.strip_suffix(":latest").unwrap_or(observed)
            }
            Self::Strata | Self::LlamaCpp | Self::LocalMaxxer | Self::OpenAiCompatible => {
                configured == observed
            }
            // A hosted provider's model identifiers are exact: `deepseek-chat` and
            // `deepseek-reasoner` are different deployments, and so is every later revision.
            Self::DeepSeek => configured == observed,
            // The cloud endpoint uses the same tag semantics as a local server, but the deployment
            // behind a tag is the service's: a local `gemma4:31b` and a cloud one are different
            // workers with different capacity and price, which is why they are different
            // connections rather than one connection with two spellings.
            Self::OllamaCloud => {
                configured.strip_suffix(":latest").unwrap_or(configured)
                    == observed.strip_suffix(":latest").unwrap_or(observed)
            }
        }
    }

    /// Read a label back, tolerating the kinds that used to be spelled in settings.
    ///
    /// An empty label means "the default local server", which is what an older settings file
    /// implied. Anything else is unknown on purpose: guessing a kind from a name would turn a
    /// typo into a connection to somewhere unplanned.
    pub fn parse(text: &str) -> Option<ProviderKind> {
        match text.trim().to_ascii_lowercase().as_str() {
            "" | "ollama" => Some(ProviderKind::Ollama),
            "strata" => Some(ProviderKind::Strata),
            "llama-cpp" | "llama_cpp" | "llamacpp" | "llama.cpp" => Some(ProviderKind::LlamaCpp),
            "deepseek" => Some(ProviderKind::DeepSeek),
            // The documented spelling, plus the underscores an older settings file might carry.
            "ollama-cloud" | "ollama_cloud" | "ollamacloud" => Some(ProviderKind::OllamaCloud),
            "localmaxxer" | "local-maxxer" | "local_maxxer" | "lmx" => {
                Some(ProviderKind::LocalMaxxer)
            }
            "openai-compatible" | "openai_compatible" | "openai" | "generic-openai"
            | "openai-chat" | "openai_chat" => Some(ProviderKind::OpenAiCompatible),
            _ => None,
        }
    }
}

impl std::fmt::Display for ProviderKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.label())
    }
}

/// How one connection's local engine may be started, once the owner reviewed it.
///
/// The owner's decision has two halves, kept together because they are made in one dialog: *what* runs
/// (an override of the discovered program or run configuration, plus extra arguments) and *whether
/// RCommander may start it without asking again* (`automatic`).
///
/// `approved_command` is the exact line the owner saw. Automatic startup re-derives the plan and
/// compares it with this: when they differ — an edited program, a new run configuration, a changed
/// endpoint — the review is required again rather than silently running different software than the one
/// that was approved.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct StartupConfig {
    /// A program the owner names instead of the one found on the search path.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub program: Option<String>,
    /// The engine's run configuration, when discovery is not what the owner wants.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run_configuration: Option<String>,
    /// Extra arguments, in order, appended after the engine's own.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub arguments: Vec<String>,
    /// True when the owner authorized starting this engine when a request needs it.
    pub automatic: bool,
    /// The exact command line the owner reviewed and approved.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub approved_command: String,
    /// When it was approved, so an old approval can be reported as old rather than current.
    #[serde(skip_serializing_if = "is_zero")]
    pub approved_at: i64,
}

fn is_zero(value: &i64) -> bool {
    *value == 0
}

impl StartupConfig {
    /// True when the owner approved this connection's startup, and with which command.
    pub fn approved(&self) -> bool {
        !self.approved_command.trim().is_empty()
    }

    /// Why this configuration cannot be used, when it cannot.
    ///
    /// A program or run configuration is a path and an argument is a word: this refuses a value that
    /// could only be a mistake, rather than passing it to a process spawn where the failure would be
    /// later and less clear.
    pub fn validate(&self) -> Result<(), String> {
        if let Some(program) = &self.program
            && (program.trim().is_empty() || program.contains('\0'))
        {
            return Err("the startup program is empty or invalid".to_string());
        }
        if let Some(configuration) = &self.run_configuration
            && configuration.trim().is_empty()
        {
            return Err("the run configuration path is empty".to_string());
        }
        if self
            .arguments
            .iter()
            .any(|argument| argument.contains('\0'))
        {
            return Err("a startup argument is invalid".to_string());
        }
        Ok(())
    }
}

/// Where a model server runs, as configured by the owner.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProviderConnection {
    /// Stable id: the catalogue's `connection_id`, a quota's account and a wallet entry all use it.
    pub id: String,
    pub kind: ProviderKind,
    /// Base URL of the server, without credentials and without a trailing slash.
    ///
    /// Empty for [`ProviderKind::LocalMaxxer`], whose endpoint is the owner-approved engine
    /// executable rather than an HTTP server.
    pub base_url: String,
    /// Owner-selected engine executable for a native process provider (LocalMaxxer).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executable: Option<String>,
    /// Optional model directory for a native process provider; empty means the engine's own
    /// standard discovery (LocalMaxxer's per-user models folder / `LMX_MODELS`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub models_dir: Option<String>,
    /// How this connection's local engine may be started (LIS.2), once the owner reviewed it.
    ///
    /// Absent means "never reviewed", which is the safe default: a connection nobody has approved is
    /// started only through the reviewed dialog, and never automatically.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub startup: Option<StartupConfig>,
    /// Owner label for the account this connection bills to; a label, not a proof of identity.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    /// The shared capacity group this connection draws on, when the owner configured one.
    ///
    /// Two connections in the same group are *known* to share one allowance, so moving work between
    /// them is not moving it to independent capacity. `None` means the relationship is unknown —
    /// which is not the same as independent, and is never presented as such.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quota_group: Option<String>,
    /// The account or billing identity this connection belongs to, when the owner declared one.
    ///
    /// This is a *different fact* from the capacity group: two connections can bill to one account
    /// while their allowances are separate, and they can draw on one allowance while billing
    /// separately. It is an owner-entered label — never a provider-reported identifier, which this
    /// build records separately and only when the provider officially states one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_group: Option<String>,
    /// Owner-facing name for a generic connection (falls back to the id when absent).
    ///
    /// Only a label for the picker and settings header: identity, routing and credential slots
    /// keep using the stable [`ProviderConnection::id`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    /// The declarative provider definition that created this connection, when it came from one.
    ///
    /// Purely provenance for the picker and diagnostics: inference never needs the definition
    /// file to exist, so removing or disabling a definition cannot break an already configured
    /// connection or silently redirect it to another provider.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub definition_id: Option<String>,
    /// Whether this connection needs a stored credential, when the owner or definition says so.
    ///
    /// `None` keeps the legacy kind-based rule (built-in providers), while a generic
    /// OpenAI-compatible connection states it explicitly instead of guessing from its URL.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requires_auth: Option<bool>,
    /// Whether streaming Chat Completions was confirmed for this connection.
    ///
    /// `None` means "not verified yet": the generic adapter tries streaming because it is the
    /// normal path, but a definition or owner can switch it off for servers that only implement
    /// non-streaming responses.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_streaming: Option<bool>,
    /// Whether `GET /v1/models` discovery is enabled for this connection.
    ///
    /// `Some(false)` skips discovery altogether and relies on [`manual_models`] plus models
    /// added by the owner, which is how servers without model listing stay usable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dynamic_models: Option<bool>,
    /// Timeout in seconds for connection tests, discovery and non-streaming requests.
    ///
    /// Zero is treated as unset. The adapter falls back to its own conservative defaults.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_seconds: Option<u64>,
    /// Timeout in seconds for a generation (including an open stream).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generation_timeout_seconds: Option<u64>,
    /// Model identifiers the owner entered, or static models declared by a definition.
    ///
    /// These stay usable when the server does not implement `/v1/models`; discovery merges them
    /// with any models the server reports.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub manual_models: Vec<String>,
    pub enabled: bool,
}

impl Default for ProviderConnection {
    fn default() -> Self {
        ProviderConnection {
            id: String::new(),
            kind: ProviderKind::default(),
            base_url: String::new(),
            executable: None,
            models_dir: None,
            startup: None,
            account: None,
            quota_group: None,
            account_group: None,
            display_name: None,
            definition_id: None,
            requires_auth: None,
            supports_streaming: None,
            dynamic_models: None,
            timeout_seconds: None,
            generation_timeout_seconds: None,
            manual_models: Vec::new(),
            // A connection the owner just configured is meant to be used; switching it off is an
            // explicit act.
            enabled: true,
        }
    }
}

impl ProviderConnection {
    /// A connection to `base_url` with the default kind.
    pub fn new(id: impl Into<String>, base_url: impl Into<String>) -> Self {
        ProviderConnection {
            id: id.into(),
            base_url: base_url.into(),
            ..ProviderConnection::default()
        }
    }

    /// Wallet key bound to this exact account and endpoint.
    pub fn provider_secret_id(&self) -> Result<String, ConnectionError> {
        self.endpoint_identity()
            .map(|endpoint| provider_secret_id(self.kind, &self.id, &endpoint))
    }

    /// The identity of this connection's endpoint for binding, resolution and credential slots.
    ///
    /// HTTP kinds normalise their base URL. A native executable provider uses its executable
    /// path, never a fabricated URL; an empty path is valid configuration until the owner picks
    /// one, and the provider reports a clear error when starting without it.
    pub fn endpoint_identity(&self) -> Result<String, ConnectionError> {
        if self.kind == ProviderKind::LocalMaxxer {
            let executable = self.executable.as_deref().unwrap_or("").trim();
            if executable
                .chars()
                .any(|c| c == '\0' || c == '\n' || c == '\r')
            {
                return Err(ConnectionError::BadUrl {
                    url: executable.to_string(),
                    why: "the engine executable path contains a control character".into(),
                });
            }
            if let Some(dir) = &self.models_dir
                && dir.chars().any(|c| c == '\0' || c == '\n' || c == '\r')
            {
                return Err(ConnectionError::BadUrl {
                    url: dir.clone(),
                    why: "the models directory path contains a control character".into(),
                });
            }
            return Ok(executable.to_string());
        }
        normalize_base_url(&self.base_url)
    }

    /// True when this connection names a native process provider rather than an HTTP server.
    pub fn is_native_process(&self) -> bool {
        self.kind == ProviderKind::LocalMaxxer
    }

    /// The executable path for a native process provider, when configured.
    pub fn executable_path(&self) -> Option<&str> {
        self.executable
            .as_deref()
            .map(str::trim)
            .filter(|path| !path.is_empty())
    }

    /// The configured model directory for a native process provider, when set.
    pub fn models_directory(&self) -> Option<&str> {
        self.models_dir
            .as_deref()
            .map(str::trim)
            .filter(|path| !path.is_empty())
    }

    /// The exact secret-store slot this connection's credential lives in.
    ///
    /// Credential identity is derived rather than declared: a credential belongs to one connection at
    /// one endpoint, so two connections can never share a slot. Exposing it as a fact is what makes
    /// "which credential is this" answerable instead of implied.
    pub fn credential_slot(&self) -> Option<String> {
        self.provider_secret_id().ok()
    }

    /// True when `kind` is a hosted service kind.
    ///
    /// The hosted-kind question is asked about a *kind* as often as about a connection, and there is one
    /// answer to it, so this is where it lives.
    pub fn kind_is_hosted(&self, kind: ProviderKind) -> bool {
        matches!(kind, ProviderKind::DeepSeek | ProviderKind::OllamaCloud)
    }

    /// True when this connection reaches a provider the device does not host.
    ///
    /// A hosted kind is never local however its URL is written: a loopback service that forwards
    /// inference somewhere else is a local *address*, not local inference.
    pub fn is_hosted_kind(&self) -> bool {
        matches!(
            self.kind,
            ProviderKind::DeepSeek | ProviderKind::OllamaCloud
        )
    }

    /// True when this connection kind authenticates with a stored credential.
    ///
    /// Built-in hosted kinds always do. A generic OpenAI-compatible connection only requires one
    /// when its definition or owner says so; the credential slot is still usable either way, so
    /// servers that accept an optional key can be configured without forcing the question.
    pub fn needs_credential(&self) -> bool {
        match self.kind {
            ProviderKind::Strata | ProviderKind::DeepSeek | ProviderKind::OllamaCloud => true,
            ProviderKind::OpenAiCompatible => self.requires_auth.unwrap_or(false),
            _ => false,
        }
    }

    /// Owner-facing label: the display name when set, otherwise the stable id.
    pub fn label(&self) -> &str {
        self.display_name
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .unwrap_or(&self.id)
    }

    /// Model identifiers configured by hand (or declared statically), cleaned and deduplicated.
    pub fn manual_model_ids(&self) -> Vec<String> {
        let mut models: Vec<String> = Vec::new();
        for raw in &self.manual_models {
            for piece in raw.split([',', '\n']) {
                let id = piece.trim();
                if !id.is_empty() && !models.iter().any(|known| known == id) {
                    models.push(id.to_string());
                }
            }
        }
        models
    }

    /// True when this connection should attempt server-side model discovery.
    pub fn dynamic_model_discovery(&self) -> bool {
        self.dynamic_models.unwrap_or(true)
    }

    /// True when streaming responses are expected to work.
    pub fn streaming_enabled(&self) -> bool {
        self.supports_streaming.unwrap_or(true)
    }

    /// True when the URL points at this machine, which is a *hint* for the first-run wizard.
    ///
    /// It is not a locality decision: only the owner may say that a model is local, because only
    /// the owner knows what a hostname or a forwarded port really reaches.
    pub fn looks_local(&self) -> bool {
        if self.kind == ProviderKind::LocalMaxxer {
            return true;
        }
        let Some((authority, _)) = split_authority(&self.base_url) else {
            return false;
        };
        let Some(host) = authority_host(&authority) else {
            return false;
        };
        matches!(
            host.to_ascii_lowercase().as_str(),
            "127.0.0.1" | "localhost" | "::1"
        )
    }

    /// Validate this connection on its own, without the catalogue around it.
    pub fn validate(&self) -> Result<(), ConnectionError> {
        if self.id.trim().is_empty() {
            return Err(ConnectionError::NoId);
        }
        if self.id.trim() != self.id {
            return Err(ConnectionError::PaddedId(self.id.clone()));
        }
        if self.kind != ProviderKind::LocalMaxxer && self.base_url.trim().is_empty() {
            return Err(ConnectionError::NoUrl(self.id.clone()));
        }
        for group in [self.quota_group.as_deref(), self.account_group.as_deref()]
            .into_iter()
            .flatten()
        {
            if group.trim().is_empty() || group.trim() != group {
                return Err(ConnectionError::QuotaGroupMalformed(self.id.clone()));
            }
        }
        self.endpoint_identity().map(|_| ())
    }
}

pub fn provider_secret_id(kind: ProviderKind, id: &str, normalized_url: &str) -> String {
    format!("ai:{}:{}:{id}:{normalized_url}", kind.label(), id.len())
}

/// Why a connection cannot be used.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConnectionError {
    NoId,
    /// Surrounding whitespace makes an id look like a different one in a file.
    PaddedId(String),
    NoUrl(String),
    /// The URL is not something the shipped transport can dial.
    BadUrl {
        url: String,
        why: String,
    },
    /// The configured shared-capacity group is empty or padded.
    ///
    /// A group that compares unequal to itself would silently turn "these share one allowance" into
    /// "these are independent", which is the one direction that must never happen by accident.
    QuotaGroupMalformed(String),
}

impl std::fmt::Display for ConnectionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ConnectionError::NoId => f.write_str("a connection needs an id"),
            ConnectionError::PaddedId(id) => {
                write!(f, "the connection id “{id}” has surrounding whitespace")
            }
            ConnectionError::NoUrl(id) => write!(f, "the connection “{id}” has no base URL"),
            ConnectionError::BadUrl { url, why } => {
                write!(f, "the base URL “{url}” cannot be used: {why}")
            }
            ConnectionError::QuotaGroupMalformed(id) => write!(
                f,
                "the shared-capacity group of “{id}” is empty or has surrounding whitespace"
            ),
        }
    }
}

/// A model the provider listed, reduced to the fields the catalogue can record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ObservedModel {
    /// The provider's own name for the model, as it must appear in a request.
    pub model_id: String,
    /// Interface features the provider advertised, verbatim.
    pub capabilities: BTreeSet<String>,
    /// Parameter count as text (`7B`), when the provider says; never a quality score.
    pub parameters: Option<String>,
    /// Size on disk, when the provider says.
    pub size_bytes: Option<u64>,
    /// Effective context limit stated by this model's listing.
    pub context_tokens: Option<NonZeroU64>,
    /// The artifact revision the provider reports, when it reports one.
    ///
    /// Recorded because it is the only thing that answers "is this the same model I measured?". A change in
    /// this digest is an artifact change, and evidence gathered against the previous one must not be
    /// presented as evidence about the new one.
    pub digest: Option<String>,
}

impl ObservedModel {
    /// One observed model with no advertised features.
    pub fn new(model_id: impl Into<String>) -> Self {
        ObservedModel {
            model_id: model_id.into(),
            capabilities: BTreeSet::new(),
            parameters: None,
            size_bytes: None,
            context_tokens: None,
            digest: None,
        }
    }
}

/// What one discovery run changed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DiscoveryReport {
    /// Catalogue ids created by this run; they arrive **switched off**.
    pub added: Vec<String>,
    /// Catalogue ids whose provider-reported metadata was refreshed.
    pub refreshed: Vec<String>,
    /// Catalogue ids whose artifact revision changed, so stale runtime evidence was retired.
    ///
    /// Different from `refreshed`: a size or capability tweak is metadata, while a new digest means the
    /// model itself was replaced and anything measured about the previous one no longer describes it.
    pub replaced: Vec<String>,
    /// Catalogue ids this connection no longer advertises. Nothing is deleted: the provider may
    /// be answering from a partially loaded server, and removing a model would silently drop the
    /// owner's price, quotas and grants.
    pub missing: Vec<String>,
    /// Provider capability names with no catalogue meaning, kept as evidence for the owner.
    pub unmapped: BTreeSet<String>,
}

impl DiscoveryReport {
    /// True when the run changed nothing.
    pub fn is_empty(&self) -> bool {
        self.added.is_empty()
            && self.refreshed.is_empty()
            && self.replaced.is_empty()
            && self.missing.is_empty()
    }
}

/// A model that can be dialed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedModel {
    /// Catalogue id, the identity used by routes, quotas and receipts.
    pub model_id: String,
    pub connection_id: String,
    pub kind: ProviderKind,
    /// Base URL with the trimmed form the transport expects. For a native process provider
    /// this is the owner-approved executable path.
    pub base_url: String,
    /// Model directory for a native process provider, when configured.
    pub models_dir: Option<String>,
    /// Name to put in the request; may repeat across connections, unlike the catalogue id.
    pub provider_model: String,
    /// True only when inference is established as running on this computer.
    ///
    /// This is derived from [`Self::locality`], kept as a named field because admission and routing ask
    /// exactly this question and must not each re-derive it.
    pub local: bool,
    /// Where inference for this model actually runs, and on what evidence.
    pub locality: crate::locality::LocalityEvidence,
    pub quota_ids: Vec<String>,
    /// Connection-specific timeout for requests, when the owner configured one.
    pub timeout_seconds: Option<u64>,
    /// Connection-specific generation timeout, when the owner configured one.
    pub generation_timeout_seconds: Option<u64>,
    /// Whether the connection expects streamed responses (defaults to true).
    pub streaming: bool,
}

impl ResolvedModel {
    /// Treat this binding as a disclosure to a remote provider, for one reviewed request.
    ///
    /// A reviewed remote send is an owner decision about *this request*, not a reclassification of the
    /// model: `local` is cleared so admission, privacy and presentation all agree, while the catalogue
    /// keeps the locality it derived from evidence.
    ///
    /// The evidence is only replaced when the derived answer was on-device. For a model that already
    /// leaves the machine, the derived evidence describes the same reality and is kept, so
    /// re-resolving the same model produces the same binding — which is what the reviewed-send
    /// round trip compares, and a fresh resolution must not look like a change of provider.
    pub fn as_reviewed_remote(mut self) -> Self {
        self.local = false;
        if self.locality.locality.is_on_device() {
            self.locality = crate::locality::LocalityEvidence {
                locality: crate::locality::Locality::Remote,
                source: crate::locality::LocalitySource::ReviewedDisclosure,
                freshness: crate::locality::Freshness::Current,
                detail: Some("you authorized this exact request as a remote send".to_string()),
            };
        }
        self
    }

    /// True when `other` is the same binding with the same locality decision.
    ///
    /// Provenance is deliberately excluded: a re-resolution may legitimately report fresher evidence for
    /// the same model and the same answer, and a reviewed send must not be refused because a note changed
    /// while the fact it describes did not.
    pub fn same_binding(&self, other: &Self) -> bool {
        self.model_id == other.model_id
            && self.connection_id == other.connection_id
            && self.provider_model == other.provider_model
            && self.base_url == other.base_url
            && self.local == other.local
    }
}

/// Why a model cannot be dialed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ResolveError {
    /// No model with this catalogue id.
    UnknownModel(String),
    /// A model (or a discovery run) names a connection the registry does not hold.
    UnknownConnection {
        model_id: Option<String>,
        connection_id: String,
    },
    /// The model is switched off; a disabled model is never dialed, even when it is the only one.
    ModelDisabled(String),
    /// The connection is switched off.
    ConnectionDisabled(String),
    /// The connection itself is unusable.
    Connection(ConnectionError),
}

impl std::fmt::Display for ResolveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ResolveError::UnknownModel(id) => write!(f, "the model “{id}” is not in the catalogue"),
            ResolveError::UnknownConnection {
                model_id,
                connection_id,
            } => match model_id {
                Some(model_id) => write!(
                    f,
                    "the model “{model_id}” refers to the unknown connection “{connection_id}”"
                ),
                None => write!(f, "the connection “{connection_id}” is not configured"),
            },
            ResolveError::ModelDisabled(id) => write!(f, "the model “{id}” is switched off"),
            ResolveError::ConnectionDisabled(id) => {
                write!(f, "the connection “{id}” is switched off")
            }
            ResolveError::Connection(error) => write!(f, "{error}"),
        }
    }
}

/// True when a provider model name carries the documented cloud marker.
///
/// Ollama serves a cloud model through a local server under a name like `gpt-oss:120b-cloud`, so the
/// immediate address being loopback proves nothing about where the inference or the data processing
/// happens. Such a model is treated as remote whatever the owner's classification says: a loopback
/// endpoint is not a locality proof, and the documented marker is the only signal this build has.
pub fn carries_cloud_marker(provider_model: &str) -> bool {
    let name = provider_model.trim().to_ascii_lowercase();
    name.ends_with("-cloud") || name.ends_with(":cloud")
}

/// Turn one catalogue model into something a transport can dial.
pub fn resolve(catalog: &ModelCatalog, model_id: &str) -> Result<ResolvedModel, ResolveError> {
    let model = catalog
        .models
        .iter()
        .find(|model| model.id == model_id)
        .ok_or_else(|| ResolveError::UnknownModel(model_id.to_string()))?;
    let connection = catalog
        .connections
        .iter()
        .find(|connection| connection.id == model.connection_id)
        .ok_or_else(|| ResolveError::UnknownConnection {
            model_id: Some(model.id.clone()),
            connection_id: model.connection_id.clone(),
        })?;
    let base_url = connection
        .endpoint_identity()
        .map_err(ResolveError::Connection)?;
    connection.validate().map_err(ResolveError::Connection)?;
    if !model.enabled {
        return Err(ResolveError::ModelDisabled(model.id.clone()));
    }
    if !connection.enabled {
        return Err(ResolveError::ConnectionDisabled(connection.id.clone()));
    }
    // Locality is derived, never asked. The strongest available evidence decides it, in the order
    // `crate::locality` documents: the provider kind, the provider's cloud model marker, an owner's
    // restriction, what the provider said about its own weights, an owner's positive statement, and
    // finally the endpoint's network position. The stored `local` flag is *legacy information*: only a
    // positive statement is carried over, because `false` was the default for every model this
    // application discovered and never meant "remote". The recorded observation is passed through so the
    // authoritative binding, the views and the admission checks all read the same evidence.
    let locality = crate::locality::classify(&crate::locality::Facts {
        kind: connection.kind,
        base_url: &base_url,
        provider_model: &model.model_id,
        owner: crate::locality::owner_statement(model.local, model.locality_override),
        runtime: model.runtime_locality.clone(),
    });
    Ok(ResolvedModel {
        model_id: model.id.clone(),
        connection_id: connection.id.clone(),
        kind: connection.kind,
        base_url,
        models_dir: connection.models_directory().map(str::to_string),
        provider_model: model.model_id.clone(),
        local: locality.locality.is_on_device(),
        locality,
        quota_ids: model.quota_ids.clone(),
        timeout_seconds: connection.timeout_seconds.filter(|seconds| *seconds > 0),
        generation_timeout_seconds: connection
            .generation_timeout_seconds
            .filter(|seconds| *seconds > 0),
        streaming: connection.streaming_enabled(),
    })
}

/// Where one catalogue model's inference runs, from what is already known.
///
/// This is the same derivation [`resolve`] performs, exposed for callers that hold a catalogue model
/// rather than a resolved binding: a settings page, a diagnostics check or a fallback candidate has to
/// answer "is this local?" **without dialing anything**. The recorded provider observation is used when
/// there is one and its freshness is reported, so the answer can be current without the question being
/// asked again; a model naming a connection the catalogue does not hold has no evidence at all, and says
/// so instead of guessing.
pub fn model_locality(
    catalog: &ModelCatalog,
    model: &crate::model_catalog::ModelProfile,
) -> crate::locality::LocalityEvidence {
    let Some(connection) = catalog
        .connections
        .iter()
        .find(|connection| connection.id == model.connection_id)
    else {
        return crate::locality::LocalityEvidence::undetermined(
            "the model names a connection the catalogue does not hold",
        );
    };
    crate::locality::classify(&crate::locality::Facts {
        kind: connection.kind,
        base_url: &connection.base_url,
        provider_model: &model.model_id,
        owner: crate::locality::owner_statement(model.local, model.locality_override),
        runtime: model.runtime_locality.clone(),
    })
}

/// Record where a provider said the weights of one model are, at the endpoint it said it at.
///
/// This is the one write path for provider-observed locality, and it records *evidence*, not a decision:
/// an observation never widens what may be disclosed — a separate authorization still governs that — and
/// the classification rules stay in [`crate::locality`]. It reports whether it found the binding, so a
/// caller never believes it recorded a fact about a model that is not in the catalogue.
///
/// The endpoint is stored with the answer because an observation describes the server that gave it; if
/// the owner later configures a different address, the stored answer is no longer evidence about it.
pub fn record_runtime_locality(
    catalog: &mut ModelCatalog,
    connection_id: &str,
    provider_model: &str,
    endpoint: &str,
    local_weights: bool,
    now: i64,
) -> bool {
    let Some(model) = catalog
        .models
        .iter_mut()
        .find(|model| model.connection_id == connection_id && model.model_id == provider_model)
    else {
        return false;
    };
    model.runtime_locality = Some(crate::locality::RuntimeLocality {
        endpoint: endpoint.trim().to_string(),
        local_weights,
        at: now,
    });
    true
}

/// Record what `connection_id` advertised at `now`, without ever overwriting an owner decision.
///
/// New models are added **disabled**: activation, price, quotas and equivalence are the owner's
/// calls, and a provider naming a capability is not an argument for sending data somewhere. Locality
/// is *derived* from evidence (`crate::locality`) and is no longer the owner's to declare, so the
/// stored `local` flag is written as legacy "no statement" rather than as a claim of remoteness. A model the provider no longer lists is reported, not
/// removed, because a partial answer from a server must not erase the owner's configuration.
pub fn observe(
    catalog: &mut ModelCatalog,
    connection_id: &str,
    observed: &[ObservedModel],
    now: i64,
) -> Result<DiscoveryReport, ResolveError> {
    let Some(connection_kind) = catalog
        .connections
        .iter()
        .find(|connection| connection.id == connection_id)
        .map(|connection| connection.kind)
    else {
        return Err(ResolveError::UnknownConnection {
            model_id: None,
            connection_id: connection_id.to_string(),
        });
    };
    // A native process provider is local by construction: RCommander launches the engine on
    // this machine, so newly discovered bindings start local and free. Other provider kinds keep
    // the owner-decided default and are never assumed local from a URL alone.
    let native_local = connection_kind == ProviderKind::LocalMaxxer;
    let mut report = DiscoveryReport::default();
    for model in observed {
        let provider_model = model.model_id.trim();
        if provider_model.is_empty() {
            continue;
        }
        let (capabilities, unmapped) = map_capabilities(&model.capabilities);
        report.unmapped.extend(unmapped.iter().cloned());
        let observed_metadata = crate::model_catalog::ObservedMetadata {
            observed_at: now,
            capabilities,
            unmapped,
            parameters: model.parameters.clone(),
            size_bytes: model.size_bytes,
            context_tokens: model
                .context_tokens
                .filter(|limit| i64::try_from(limit.get()).is_ok()),
            digest: model.digest.clone(),
        };
        // The binding is (connection, provider model), not the local id: renaming a catalogue id
        // must not make discovery add the same server model a second time.
        let existing = catalog.models.iter_mut().find(|candidate| {
            candidate.connection_id == connection_id && candidate.model_id == provider_model
        });
        match existing {
            Some(existing) => {
                let previous = existing.observed.clone();
                if previous.as_ref() != Some(&observed_metadata) {
                    // The artifact changed under the same identifier: what a probe said about the previous
                    // one is not evidence about this one, so it is retired rather than carried over.
                    if previous
                        .as_ref()
                        .and_then(|observed| observed.digest.as_deref())
                        .zip(observed_metadata.digest.as_deref())
                        .is_some_and(|(before, after)| before != after)
                    {
                        existing.runtime_locality = None;
                        // A check measured the previous artifact; the new one is a different model
                        // for every purpose that evidence is used for.
                        existing.probed = None;
                        report.replaced.push(existing.id.clone());
                    }
                    existing.observed = Some(observed_metadata);
                    report.refreshed.push(existing.id.clone());
                }
            }
            None => {
                let id = unused_model_id(catalog, connection_id, provider_model, now);
                report.added.push(id.clone());
                catalog.models.push(ModelProfile {
                    id,
                    connection_id: connection_id.to_string(),
                    model_id: provider_model.to_string(),
                    // Switched off until the owner says otherwise.
                    enabled: false,
                    local: native_local,
                    price_class: native_local.then_some(0),
                    // The provider reported the effective working context it will use; prefill
                    // the owner's configurable context so the first chat is not blocked by an
                    // unnecessary unknown-context prompt. The owner can still change it.
                    context_tokens: native_local
                        .then(|| {
                            observed_metadata
                                .context_tokens
                                .map(std::num::NonZeroU64::get)
                        })
                        .flatten(),
                    observed: Some(observed_metadata),
                    ..ModelProfile::default()
                });
            }
        }
    }
    let advertised: BTreeSet<&str> = observed.iter().map(|model| model.model_id.trim()).collect();
    report.missing = catalog
        .models
        .iter()
        .filter(|model| model.connection_id == connection_id)
        .filter(|model| !advertised.contains(model.model_id.as_str()))
        .map(|model| model.id.clone())
        .collect();
    Ok(report)
}

/// Map provider-advertised feature names onto catalogue capabilities.
///
/// Only what the provider itself says is mapped, and only names this list knows: a model's name
/// or parameter count is never evidence of a capability, and an unrecognised name is reported
/// instead of guessed at.
fn map_capabilities(advertised: &BTreeSet<String>) -> (BTreeSet<Capability>, BTreeSet<String>) {
    let mut mapped = BTreeSet::new();
    let mut unmapped = BTreeSet::new();
    for name in advertised {
        match advertised_capability(name) {
            Some(capability) => {
                mapped.insert(capability);
            }
            None => {
                unmapped.insert(name.clone());
            }
        }
    }
    (mapped, unmapped)
}

fn advertised_capability(name: &str) -> Option<Capability> {
    match name.trim().to_ascii_lowercase().as_str() {
        "completion" | "text" | "generate" => Some(Capability::Text),
        "tools" | "tool_calling" | "tool-use" | "function_calling" => Some(Capability::ToolCalling),
        "vision" | "image_input" | "multimodal" => Some(Capability::ImageInput),
        "embedding" | "embeddings" => Some(Capability::Embeddings),
        "thinking" | "reasoning" => Some(Capability::Reasoning),
        _ => None,
    }
}

/// A catalogue id for a newly discovered model, unique in the catalogue.
fn unused_model_id(
    catalog: &ModelCatalog,
    connection_id: &str,
    provider_model: &str,
    now: i64,
) -> String {
    let base = format!("{connection_id}:{provider_model}");
    let taken = |id: &str| catalog.models.iter().any(|model| model.id == id);
    if !taken(&base) {
        return base;
    }
    for suffix in 2..1_000 {
        let candidate = format!("{base}#{suffix}");
        if !taken(&candidate) {
            return candidate;
        }
    }
    // A thousand catalogue entries for one provider model is not a real case; time keeps the id
    // unique instead of panicking in a discovery run.
    format!("{base}#{now}")
}

/// Split a base URL into `(authority, path prefix)`.
///
/// Accepts the forms the shipped transport accepts: optional `http://` or `https://`, a host that
/// must not be empty, an optional numeric port, and an optional path prefix.
fn split_authority(base_url: &str) -> Option<(String, String)> {
    let trimmed = base_url.trim();
    let without_scheme = match trimmed.split_once("://") {
        Some((_, rest)) => rest,
        None => trimmed,
    };
    if without_scheme.is_empty() || without_scheme.starts_with('/') {
        return None;
    }
    let (authority, path) = match without_scheme.split_once('/') {
        Some((authority, rest)) => (authority, format!("/{rest}")),
        None => (without_scheme, String::new()),
    };
    if authority.is_empty() {
        return None;
    }
    Some((authority.to_string(), path))
}

/// The bare host of an authority, without a port and without the brackets of an IPv6 literal.
fn authority_host(authority: &str) -> Option<String> {
    if let Some(rest) = authority.strip_prefix('[') {
        let (host, after) = rest.split_once(']')?;
        if host.is_empty() || (!after.is_empty() && !after.starts_with(':')) {
            return None;
        }
        return Some(host.to_string());
    }
    match authority.split_once(':') {
        Some((host, _port)) => Some(host.to_string()),
        None => Some(authority.to_string()),
    }
}

/// The port of an authority, when it carries one.
fn authority_port(authority: &str) -> Option<&str> {
    if let Some(rest) = authority.strip_prefix('[') {
        let (_host, after) = rest.split_once(']')?;
        return after.strip_prefix(':');
    }
    authority.split_once(':').map(|(_host, port)| port)
}

/// Whether an adapter's reported kind and base URL identify a local provider.
///
/// Native process providers (LocalMaxxer) have no URL at all; their base_url is an executable
/// path, so a URL-only locality check would misclassify them as remote and refuse private work.
pub fn provider_endpoint_is_local(kind_label: &str, base_url: &str) -> bool {
    match ProviderKind::parse(kind_label) {
        Some(ProviderKind::LocalMaxxer) => true,
        Some(kind) => ProviderConnection {
            kind,
            base_url: base_url.to_string(),
            ..ProviderConnection::default()
        }
        .looks_local(),
        None => ProviderConnection::new("provider", base_url).looks_local(),
    }
}

/// The LocalMaxxer engine executable installed for the current user, when one exists.
///
/// This only proposes a path for detection and prefill. A path is still shown to the owner
/// for confirmation and the adapter validates the engine's own `hello` identity before use.
pub fn default_localmaxxer_executable() -> Option<std::path::PathBuf> {
    let mut candidates = Vec::new();
    if let Some(path) = std::env::var_os("LOCALMAXXER_ENGINE") {
        candidates.push(std::path::PathBuf::from(path));
    }
    #[cfg(windows)]
    {
        if let Some(program_files) = std::env::var_os("ProgramFiles") {
            candidates.push(
                std::path::PathBuf::from(program_files)
                    .join("LocalMaxxer")
                    .join("resources")
                    .join("engine")
                    .join("lmx-engine.exe"),
            );
        }
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            candidates.push(
                std::path::PathBuf::from(local)
                    .join("LocalMaxxer")
                    .join("app")
                    .join("resources")
                    .join("engine")
                    .join("lmx-engine.exe"),
            );
        }
    }
    #[cfg(not(windows))]
    {
        if let Some(home) = std::env::var_os("HOME") {
            candidates.push(
                std::path::PathBuf::from(home)
                    .join(".local")
                    .join("share")
                    .join("LocalMaxxer")
                    .join("app")
                    .join("resources")
                    .join("engine")
                    .join("lmx-engine"),
            );
        }
    }
    candidates.into_iter().find(|path| path.is_file())
}

/// The LocalMaxxer per-user model directory, when it exists.
pub fn default_localmaxxer_models_dir() -> Option<std::path::PathBuf> {
    if let Some(path) = std::env::var_os("LMX_MODELS") {
        let path = std::path::PathBuf::from(path);
        if path.is_dir() {
            return Some(path);
        }
    }
    let mut candidates = Vec::new();
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        candidates.push(
            std::path::PathBuf::from(local)
                .join("LocalMaxxer")
                .join("models"),
        );
    }
    if let Some(data) = std::env::var_os("XDG_DATA_HOME") {
        candidates.push(
            std::path::PathBuf::from(data)
                .join("LocalMaxxer")
                .join("models"),
        );
    }
    if let Some(home) = std::env::var_os("HOME") {
        candidates.push(
            std::path::PathBuf::from(home)
                .join(".local")
                .join("share")
                .join("LocalMaxxer")
                .join("models"),
        );
    }
    candidates.into_iter().find(|path| path.is_dir())
}

/// The base URL in the form the transport expects, or the reason it cannot be dialed.
pub fn normalize_base_url(base_url: &str) -> Result<String, ConnectionError> {
    let url = base_url.trim();
    if url.is_empty() {
        return Err(ConnectionError::BadUrl {
            url: String::new(),
            why: "it is empty".into(),
        });
    }
    if url.chars().any(char::is_whitespace) {
        return Err(ConnectionError::BadUrl {
            url: url.to_string(),
            why: "it contains whitespace".into(),
        });
    }
    if let Some((scheme, _)) = url.split_once("://") {
        match scheme.to_ascii_lowercase().as_str() {
            "http" | "https" => {}
            other => {
                return Err(ConnectionError::BadUrl {
                    url: url.to_string(),
                    why: format!("the scheme “{other}” is neither http nor https"),
                });
            }
        }
    }
    if url.contains('?') || url.contains('#') {
        return Err(ConnectionError::BadUrl {
            url: url.to_string(),
            why: "a base URL cannot carry a query or a fragment".into(),
        });
    }
    let Some((authority, _)) = split_authority(url) else {
        return Err(ConnectionError::BadUrl {
            url: url.to_string(),
            why: "there is no host".into(),
        });
    };
    // Credentials belong in the wallet, never in a URL that ends up in a settings file, an audit
    // line and a screenshot.
    if authority.contains('@') {
        return Err(ConnectionError::BadUrl {
            url: url.to_string(),
            why: "credentials do not belong in a base URL; use the credential wallet".into(),
        });
    }
    if authority_host(&authority)
        .filter(|host| !host.is_empty())
        .is_none()
    {
        let why = if authority.starts_with('[') {
            "the IPv6 host is incomplete"
        } else {
            "there is no host"
        };
        return Err(ConnectionError::BadUrl {
            url: url.to_string(),
            why: why.into(),
        });
    }
    if let Some(port) = authority_port(&authority) {
        if port == "0" {
            return Err(ConnectionError::BadUrl {
                url: url.to_string(),
                why: "port 0 is not a server".into(),
            });
        }
        port.parse::<u16>().map_err(|_| ConnectionError::BadUrl {
            url: url.to_string(),
            why: format!("the port “{port}” is not a number in 1..=65535"),
        })?;
    }
    Ok(url.trim_end_matches('/').to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model_catalog::{QuotaPeriod, QuotaWindow, RoutingPreference, TokenQuota};

    const NOON: i64 = 1_795_780_800;

    fn catalog() -> ModelCatalog {
        ModelCatalog {
            connections: vec![
                ProviderConnection::new("default", "http://127.0.0.1:11434"),
                ProviderConnection {
                    id: "remote".into(),
                    kind: ProviderKind::Ollama,
                    base_url: "http://models.example.com:11434".into(),
                    account: Some("work".into()),
                    ..ProviderConnection::default()
                },
            ],
            quotas: vec![TokenQuota {
                id: "pool".into(),
                tokens: 1_000,
                period: QuotaPeriod::Hour,
                window: QuotaWindow::Rolling,
            }],
            models: vec![ModelProfile {
                id: "local".into(),
                connection_id: "default".into(),
                model_id: "tiny:1b".into(),
                enabled: true,
                local: true,
                quota_ids: vec!["pool".into()],
                ..ModelProfile::default()
            }],
            routes: vec![RoutingPreference {
                task: "default".into(),
                model_ids: vec!["local".into()],
                ..RoutingPreference::default()
            }],
        }
    }

    fn observed(names: &[&str]) -> Vec<ObservedModel> {
        names
            .iter()
            .map(|name| ObservedModel {
                model_id: (*name).to_string(),
                capabilities: ["completion".to_string()].into_iter().collect(),
                ..ObservedModel::new(*name)
            })
            .collect()
    }

    #[test]
    fn only_ollama_recognizes_the_implicit_default_model_tag() {
        assert!(ProviderKind::Ollama.matches_model_id("fixture", "fixture:latest"));
        assert!(!ProviderKind::Strata.matches_model_id("fixture", "fixture:latest"));
        assert!(ProviderKind::Strata.matches_model_id("fixture:latest", "fixture:latest"));
    }

    #[test]
    fn a_new_artifact_digest_retires_the_previous_capability_check() {
        // A check measured one artifact. When the provider reports a different digest under the
        // same name, the measurement no longer describes what will answer, so it is retired.
        let mut catalog = catalog();
        catalog.models[0].probed = Some(crate::model_catalog::ProbedCapacity {
            architecture_context: Some(32_768),
            probed_at: NOON,
            ..crate::model_catalog::ProbedCapacity::default()
        });
        let mut first = observed(&["tiny:1b"]);
        first[0].digest = Some("sha256:first".into());
        observe(&mut catalog, "default", &first, NOON).unwrap();
        assert!(
            catalog.models[0].probed.is_some(),
            "the first listing is the artifact the check measured"
        );
        let mut second = observed(&["tiny:1b"]);
        second[0].digest = Some("sha256:second".into());
        let report = observe(&mut catalog, "default", &second, NOON + 1).unwrap();
        assert_eq!(report.replaced, vec!["local".to_string()]);
        assert!(
            catalog.models[0].probed.is_none(),
            "a different artifact invalidates the measurement"
        );
    }

    #[test]
    fn a_legacy_single_server_becomes_the_default_connection() {
        let connection = ProviderConnection::new("default", "http://127.0.0.1:11434");
        assert_eq!(connection.validate(), Ok(()));
        assert_eq!(connection.kind, ProviderKind::Ollama);
        assert!(
            connection.enabled,
            "a configured connection is meant to be used"
        );
        assert!(connection.looks_local());
        assert_eq!(ProviderKind::parse(" Ollama "), Some(ProviderKind::Ollama));
        assert_eq!(ProviderKind::parse(""), Some(ProviderKind::Ollama));
        assert_eq!(
            ProviderKind::parse("openai-compatible"),
            Some(ProviderKind::OpenAiCompatible),
            "the generic OpenAI-compatible adapter is a first-class kind"
        );
        assert_eq!(
            ProviderKind::parse("unknown-provider"),
            None,
            "a kind with no adapter is not invented"
        );
        assert_eq!(ProviderKind::default().to_string(), "ollama");
    }

    #[test]
    fn a_model_resolves_to_its_connection_and_provider_name() {
        let catalog = catalog();
        let resolved = resolve(&catalog, "local").expect("a configured, enabled model resolves");
        assert_eq!(resolved.connection_id, "default");
        assert_eq!(resolved.kind, ProviderKind::Ollama);
        assert_eq!(resolved.base_url, "http://127.0.0.1:11434");
        assert_eq!(resolved.provider_model, "tiny:1b");
        assert!(resolved.local);
        assert_eq!(resolved.quota_ids, vec!["pool".to_string()]);
        assert_eq!(
            resolve(&catalog, "nope"),
            Err(ResolveError::UnknownModel("nope".into()))
        );
    }

    #[test]
    fn a_switched_off_model_or_connection_does_not_resolve() {
        let mut catalog = catalog();
        catalog.models[0].enabled = false;
        assert_eq!(
            resolve(&catalog, "local"),
            Err(ResolveError::ModelDisabled("local".into()))
        );
        catalog.models[0].enabled = true;
        catalog.connections[0].enabled = false;
        assert_eq!(
            resolve(&catalog, "local"),
            Err(ResolveError::ConnectionDisabled("default".into()))
        );
    }

    #[test]
    fn a_model_whose_connection_was_removed_is_refused_with_both_ids() {
        let mut catalog = catalog();
        catalog.connections.remove(0);
        assert_eq!(
            resolve(&catalog, "local"),
            Err(ResolveError::UnknownConnection {
                model_id: Some("local".into()),
                connection_id: "default".into(),
            })
        );
    }

    #[test]
    fn provider_urls_accept_https_and_refuse_credentials_or_other_schemes() {
        let embedded = ProviderConnection::new("x", "http://user:secret@127.0.0.1:11434");
        let error = embedded.validate().unwrap_err().to_string();
        assert!(error.contains("credential wallet"), "message: {error}");
        let tls = ProviderConnection::new("x", "https://models.example.com");
        assert!(tls.validate().is_ok());
        assert!(
            ProviderConnection::new("x", "ftp://models.example.com")
                .validate()
                .is_err()
        );
        assert!(ProviderConnection::new("x", "http://").validate().is_err());
        assert!(
            ProviderConnection::new("x", "127.0.0.1:notaport")
                .validate()
                .is_err()
        );
        assert!(
            ProviderConnection::new("x", "http://h:0")
                .validate()
                .is_err()
        );
        assert!(
            ProviderConnection::new("x", "http://[::1")
                .validate()
                .is_err()
        );
        assert_eq!(
            ProviderConnection::new("x", "http://[::1]:11434/").validate(),
            Ok(())
        );
        assert_eq!(
            normalize_base_url("HTTP://models.example.com/ollama/"),
            Ok("HTTP://models.example.com/ollama".into())
        );
        assert_eq!(
            ProviderConnection::new(" padded", "http://h").validate(),
            Err(ConnectionError::PaddedId(" padded".into()))
        );
    }

    #[test]
    fn discovery_adds_models_switched_off_and_leaves_owner_decisions_alone() {
        let mut catalog = catalog();
        let report = observe(
            &mut catalog,
            "default",
            &observed(&["tiny:1b", "big:7b"]),
            NOON,
        )
        .unwrap();
        assert_eq!(report.added, vec!["default:big:7b".to_string()]);
        assert_eq!(report.refreshed, vec!["local".to_string()]);
        let added = catalog
            .models
            .iter()
            .find(|model| model.id == "default:big:7b")
            .expect("the advertised model was added");
        assert!(!added.enabled, "a discovered model waits for the owner");
        assert!(!added.local, "locality is never inferred from an address");
        assert!(added.price_class.is_none());
        assert!(added.quota_ids.is_empty());
        assert_eq!(
            added.observed.as_ref().map(|seen| seen.observed_at),
            Some(NOON)
        );
        // The owner's own model keeps its price, locality and quotas.
        let local = catalog
            .models
            .iter()
            .find(|model| model.id == "local")
            .unwrap();
        assert!(local.local);
        assert!(local.enabled);
        assert_eq!(local.quota_ids, vec!["pool".to_string()]);
        assert_eq!(
            local.observed.as_ref().map(|seen| seen.observed_at),
            Some(NOON),
            "the provider metadata is recorded next to the owner's decisions"
        );
    }

    #[test]
    fn discovery_keeps_unrecognised_capability_names_as_evidence() {
        let mut catalog = catalog();
        let mut model = ObservedModel::new("tiny:1b");
        model.capabilities = ["completion", "tools", "thinking", "sparkle-mode"]
            .into_iter()
            .map(str::to_string)
            .collect();
        model.parameters = Some("1B".into());
        model.size_bytes = Some(900 * 1024 * 1024);
        observe(&mut catalog, "default", &[model], NOON).unwrap();
        let local = catalog
            .models
            .iter()
            .find(|model| model.id == "local")
            .unwrap();
        let seen = local.observed.as_ref().unwrap();
        assert_eq!(
            seen.capabilities,
            [
                Capability::Text,
                Capability::ToolCalling,
                Capability::Reasoning
            ]
            .into_iter()
            .collect()
        );
        assert_eq!(
            seen.unmapped,
            ["sparkle-mode".to_string()].into_iter().collect(),
            "an unknown name is kept verbatim, not guessed at"
        );
        assert_eq!(seen.parameters.as_deref(), Some("1B"));
        assert_eq!(seen.size_bytes, Some(900 * 1024 * 1024));
        // Advertised features become usable evidence, but never a price or a locality.
        assert_eq!(
            local.effective_capabilities(),
            [
                Capability::Text,
                Capability::ToolCalling,
                Capability::Reasoning
            ]
            .into_iter()
            .collect()
        );
        assert_eq!(local.capabilities, BTreeSet::new(), "the owner set nothing");
        assert!(
            local.specialties.is_empty(),
            "no specialty is invented either"
        );
        assert!(local.price_class.is_none());
    }

    #[test]
    fn a_second_run_with_the_same_answer_changes_nothing() {
        let mut catalog = catalog();
        let first = observe(&mut catalog, "default", &observed(&["tiny:1b"]), NOON).unwrap();
        assert_eq!(first.refreshed, vec!["local".to_string()]);
        let second = observe(&mut catalog, "default", &observed(&["tiny:1b"]), NOON).unwrap();
        assert!(second.is_empty(), "no new evidence, no rewrite: {second:?}");
        // A later observation is recorded as newer evidence.
        let third = observe(&mut catalog, "default", &observed(&["tiny:1b"]), NOON + 60).unwrap();
        assert_eq!(third.refreshed, vec!["local".to_string()]);
        assert_eq!(
            catalog.models[0]
                .observed
                .as_ref()
                .map(|seen| seen.observed_at),
            Some(NOON + 60)
        );
    }

    #[test]
    fn a_model_the_provider_stopped_listing_is_reported_not_deleted() {
        let mut catalog = catalog();
        let report = observe(&mut catalog, "default", &observed(&["other:1b"]), NOON).unwrap();
        assert_eq!(report.missing, vec!["local".to_string()]);
        assert!(
            catalog.models.iter().any(|model| model.id == "local"),
            "an owner's configuration survives a partial model list"
        );
    }

    #[test]
    fn discovery_needs_a_configured_connection_and_never_reuses_an_id() {
        let mut catalog = catalog();
        assert_eq!(
            observe(&mut catalog, "ghost", &observed(&["x"]), NOON),
            Err(ResolveError::UnknownConnection {
                model_id: None,
                connection_id: "ghost".into(),
            })
        );
        // An owner already used the obvious id for something else.
        catalog.models.push(ModelProfile {
            id: "default:big:7b".into(),
            connection_id: "remote".into(),
            model_id: "same-name-on-another-server".into(),
            ..ModelProfile::default()
        });
        let report = observe(&mut catalog, "default", &observed(&["big:7b"]), NOON).unwrap();
        assert_eq!(report.added, vec!["default:big:7b#2".to_string()]);
        assert_eq!(catalog.validate(), Ok(()));
    }

    #[test]
    fn a_shared_capacity_group_must_be_a_real_label_and_survives_a_catalogue_round_trip() {
        // The group is the one explicit statement this build can make about two connections drawing
        // on one allowance, so it is validated rather than trimmed into something else, and it is
        // part of the catalogue file rather than a runtime-only note.
        let mut connection = ProviderConnection::new("work", "https://api.example.test");
        connection.quota_group = Some(" team-plan ".into());
        assert_eq!(
            connection.validate(),
            Err(ConnectionError::QuotaGroupMalformed("work".into()))
        );
        connection.quota_group = Some(String::new());
        assert_eq!(
            connection.validate(),
            Err(ConnectionError::QuotaGroupMalformed("work".into()))
        );
        connection.quota_group = Some("team-plan".into());
        assert_eq!(connection.validate(), Ok(()));
        // A connection written with a group reads back with it; one written without a group never
        // gains a field it did not state.
        let text = toml::to_string(&connection).unwrap();
        assert!(text.contains("team-plan"), "{text}");
        let back: ProviderConnection = toml::from_str(&text).unwrap();
        assert_eq!(back.quota_group.as_deref(), Some("team-plan"));
        let mut plain = ProviderConnection::new("plain", "https://api.example.test");
        plain.quota_group = None;
        let text = toml::to_string(&plain).unwrap();
        assert!(!text.contains("quota_group"), "{text}");
    }

    #[test]
    fn a_cloud_model_forwarded_through_a_local_server_is_never_local() {
        // The assignment's distinction, as a rule: a loopback endpoint does not prove that inference
        // or data processing stays on this machine. `gpt-oss:120b-cloud` served by a local Ollama is a
        // remote model, whatever the owner's classification says, because the provider documents the
        // marker and nothing else in this build can tell.
        let catalogue = ModelCatalog {
            connections: vec![ProviderConnection::new("local", "http://127.0.0.1:11434")],
            models: vec![
                ModelProfile {
                    id: "local-model".into(),
                    connection_id: "local".into(),
                    model_id: "qwen2.5-coder:7b".into(),
                    enabled: true,
                    local: true,
                    ..ModelProfile::default()
                },
                ModelProfile {
                    id: "cloud-model".into(),
                    connection_id: "local".into(),
                    model_id: "gpt-oss:120b-cloud".into(),
                    enabled: true,
                    // The owner marked it local, which is a mistake this rule corrects: the address is
                    // loopback but the model is not.
                    local: true,
                    ..ModelProfile::default()
                },
            ],
            ..ModelCatalog::default()
        };
        let local = resolve(&catalogue, "local-model").unwrap();
        assert!(local.local, "a genuinely local model stays local");
        let cloud = resolve(&catalogue, "cloud-model").unwrap();
        assert!(
            !cloud.local,
            "a documented cloud model is remote however its address reads"
        );
        // The predicate itself, so the rule is stated once.
        assert!(carries_cloud_marker("gpt-oss:120b-cloud"));
        assert!(carries_cloud_marker("gemma4:31b-cloud"));
        assert!(carries_cloud_marker("model:cloud"));
        assert!(!carries_cloud_marker("qwen2.5-coder:7b"));
        assert!(!carries_cloud_marker("cloudy:7b"));
    }

    #[test]
    fn the_cloud_connection_is_its_own_hosted_kind_with_same_tag_semantics() {
        let cloud = ProviderConnection {
            id: "cloud".into(),
            kind: ProviderKind::OllamaCloud,
            base_url: ProviderKind::OllamaCloud.default_url().to_string(),
            ..ProviderConnection::default()
        };
        assert!(cloud.is_hosted_kind());
        assert!(cloud.needs_credential());
        assert!(!cloud.looks_local());
        assert_eq!(ProviderKind::OllamaCloud.label(), "ollama-cloud");
        assert_eq!(
            ProviderKind::parse("ollama-cloud"),
            Some(ProviderKind::OllamaCloud)
        );
        assert_eq!(
            ProviderKind::parse("ollama_cloud"),
            Some(ProviderKind::OllamaCloud)
        );
        assert_eq!(ProviderKind::default(), ProviderKind::Ollama);
        // The tag semantics match a local server, because the protocol is the same; the deployment
        // behind a tag does not, which is why these are two connections rather than one.
        assert!(ProviderKind::OllamaCloud.matches_model_id("gemma4:31b", "gemma4:31b:latest"));
        assert!(!ProviderKind::OllamaCloud.matches_model_id("gemma4:31b", "gemma4:27b"));
        // A local connection is a different kind and stays non-hosted.
        assert!(!ProviderConnection::new("local", "http://127.0.0.1:11434").is_hosted_kind());
    }

    #[test]
    fn a_loopback_address_is_only_a_hint_about_locality() {
        let local = ProviderConnection::new("a", "http://localhost:11434");
        let v6 = ProviderConnection::new("b", "http://[::1]:11434");
        let lan = ProviderConnection::new("c", "http://192.168.1.10:11434");
        let named = ProviderConnection::new("d", "http://gpu-box:11434");
        assert!(local.looks_local() && v6.looks_local());
        assert!(!lan.looks_local() && !named.looks_local());
        // The hint never writes locality into a profile; only the owner does that.
        let mut catalog = catalog();
        observe(&mut catalog, "default", &observed(&["tiny:1b"]), NOON).unwrap();
        assert!(
            catalog
                .models
                .iter()
                .all(|model| model.id != "default:tiny:1b")
        );
    }

    #[test]
    fn a_recorded_observation_is_used_and_a_contradiction_leaves_the_question_open() {
        // The catalogue can hold what a provider said about its own weights. Until something asks, the
        // answer follows from configuration; once the answer is recorded, it is used — and reported as
        // an observation rather than as configuration.
        let mut catalog = ModelCatalog {
            connections: vec![ProviderConnection::new("engine", "http://127.0.0.1:11434")],
            models: vec![ModelProfile {
                id: "chosen".into(),
                connection_id: "engine".into(),
                model_id: "qwen3:8b".into(),
                enabled: true,
                // A legacy positive statement, which must not survive a contradiction.
                local: true,
                ..ModelProfile::default()
            }],
            ..ModelCatalog::default()
        };
        let before = resolve(&catalog, "chosen").unwrap();
        assert!(before.local);
        assert_eq!(
            before.locality.source,
            crate::locality::LocalitySource::OwnerStatement
        );
        assert_eq!(
            before.locality.freshness,
            crate::locality::Freshness::NeverObserved
        );

        // The provider confirms the weights are here: the verdict is the same and the evidence is not.
        assert!(record_runtime_locality(
            &mut catalog,
            "engine",
            "qwen3:8b",
            "http://127.0.0.1:11434",
            true,
            NOON
        ));
        let confirmed = resolve(&catalog, "chosen").unwrap();
        assert!(confirmed.local);
        assert_eq!(
            confirmed.locality.source,
            crate::locality::LocalitySource::VerifiedLocalWeights
        );
        assert_eq!(
            confirmed.locality.freshness,
            crate::locality::Freshness::Observed { at: NOON }
        );

        // Now the provider says its weights are elsewhere. The owner's statement cannot overrule an
        // observation, so the binding is not local and the private-data gate is not satisfied.
        assert!(record_runtime_locality(
            &mut catalog,
            "engine",
            "qwen3:8b",
            "http://127.0.0.1:11434",
            false,
            NOON + 60
        ));
        let contradicted = resolve(&catalog, "chosen").unwrap();
        assert!(!contradicted.local);
        assert_eq!(
            contradicted.locality.locality,
            crate::locality::Locality::Unknown,
            "a forwarding proxy is not an accusation of remoteness"
        );
        assert!(crate::admission::requires_remote_authorization(
            &catalog,
            catalog.models.iter().find(|m| m.id == "chosen").unwrap()
        ));

        // An observation describes the server that gave it. Moving the endpoint retires the answer
        // instead of carrying it to the new address.
        catalog.connections[0].base_url = "http://127.0.0.1:11435".into();
        let moved = resolve(&catalog, "chosen").unwrap();
        assert!(moved.local);
        assert_eq!(
            moved.locality.freshness,
            crate::locality::Freshness::NeverObserved,
            "the old server's answer does not describe the new one"
        );

        // And a recording that names no binding is refused rather than silently dropped.
        assert!(!record_runtime_locality(
            &mut catalog,
            "engine",
            "another-model",
            "http://127.0.0.1:11435",
            true,
            NOON
        ));
    }
    #[test]
    fn localmaxxer_connection_is_a_native_executable_identity_not_a_url() {
        use crate::locality::{Locality, LocalitySource};
        let mut connection = ProviderConnection {
            id: "lmx".into(),
            kind: ProviderKind::LocalMaxxer,
            executable: Some("C:/Program Files/LocalMaxxer/resources/engine/lmx-engine.exe".into()),
            models_dir: Some("D:/models/localmaxxer".into()),
            ..ProviderConnection::default()
        };
        assert!(connection.validate().is_ok());
        assert_eq!(
            connection.endpoint_identity().unwrap(),
            "C:/Program Files/LocalMaxxer/resources/engine/lmx-engine.exe"
        );
        assert!(connection.looks_local());
        assert!(connection.is_native_process());
        assert!(!connection.needs_credential());
        assert_eq!(
            connection.provider_secret_id().unwrap(),
            provider_secret_id(
                ProviderKind::LocalMaxxer,
                "lmx",
                "C:/Program Files/LocalMaxxer/resources/engine/lmx-engine.exe"
            )
        );
        assert_eq!(
            ProviderKind::parse("LocalMaxxer"),
            Some(ProviderKind::LocalMaxxer)
        );
        assert_eq!(ProviderKind::parse("lmx"), Some(ProviderKind::LocalMaxxer));
        assert_eq!(ProviderKind::LocalMaxxer.label(), "localmaxxer");
        assert!(ProviderKind::LocalMaxxer.serves_local_inference());
        assert!(ProviderKind::LocalMaxxer.model_management().discover);
        assert!(!ProviderKind::LocalMaxxer.model_management().install);

        let catalogue = ModelCatalog {
            connections: vec![connection.clone()],
            models: vec![crate::model_catalog::ModelProfile {
                id: "lmx-qwen".into(),
                connection_id: "lmx".into(),
                model_id: "qwen4-35b-a3b".into(),
                enabled: true,
                ..Default::default()
            }],
            ..ModelCatalog::default()
        };
        let resolved = resolve(&catalogue, "lmx-qwen").unwrap();
        assert_eq!(resolved.kind, ProviderKind::LocalMaxxer);
        assert_eq!(resolved.base_url, connection.executable.as_deref().unwrap());
        assert_eq!(
            resolved.models_dir.as_deref(),
            Some("D:/models/localmaxxer")
        );
        assert!(resolved.local);
        assert_eq!(resolved.locality.locality, Locality::OnDevice);
        assert_eq!(resolved.locality.source, LocalitySource::NativeExecutable);

        let mut discovered = ModelCatalog {
            connections: vec![connection.clone()],
            ..ModelCatalog::default()
        };
        let mut observed = crate::providers::ObservedModel::new("qwen4-35b-a3b");
        observed.context_tokens = std::num::NonZeroU64::new(32_768);
        observed.capabilities.insert("completion".into());
        observe(&mut discovered, "lmx", &[observed], 10).unwrap();
        let native = &discovered.models[0];
        assert!(native.local, "native process models start local");
        assert_eq!(native.price_class, Some(0));
        assert_eq!(native.context_tokens, Some(32_768));
        assert!(
            !native.enabled,
            "discovery still leaves enabling to the owner"
        );

        // An empty executable is allowed while configuring, never fabricated as a URL.
        connection.executable = None;
        assert!(connection.validate().is_ok());
        assert_eq!(connection.endpoint_identity().unwrap(), "");
        // A control character in the owner-provided path is refused before process creation.
        connection.executable = Some("bad\npath".into());
        assert!(connection.validate().is_err());
    }
}
