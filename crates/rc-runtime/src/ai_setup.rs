//! Discover, verify and review a local Ollama Chat configuration.

use crate::model_verification::{self, Progress, Run, TestRequest, VerificationError};
use rc_core::admission::{Requirement, admit};
use rc_core::config::Agent;
use rc_core::model_catalog::{Capability, ModelCatalog, RoutingPreference};
use rc_core::providers::{self, ObservedModel, ProviderConnection};
use rc_core::quota::QuotaLedger;
use rc_llm::{Model, Provider, StreamControl};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SetupError {
    UnsupportedEndpoint,
    Unreachable,
    NoModels,
    LocalityUnknown,
    Disabled,
    DisabledConnection,
    RemoteBinding,
    NoText,
    AmbiguousConnection,
    InvalidCatalogue,
    LedgerUnavailable,
    TestFailed,
    Cancelled,
    TimedOut,
    Stale,
    Verification(VerificationError),
}

impl From<VerificationError> for SetupError {
    fn from(error: VerificationError) -> Self {
        Self::Verification(error)
    }
}

/// A successfully tested change. Applying it checks that the reviewed catalogue is current.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalSetupPlan {
    draft: ReviewedCatalogue,
    pub provider_url: String,
    pub selected_model: String,
    pub capabilities: Vec<String>,
    pub chat_order: Vec<String>,
    /// Existing model's enabled/local flags changed with explicit consent.
    pub model_reclassified: bool,
    /// The previously disabled shared connection is enabled in the reviewed draft.
    pub connection_enabled: bool,
}

impl LocalSetupPlan {
    pub fn apply(&self, agent: &mut Agent) -> Result<(), SetupError> {
        self.draft.apply(agent)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ReviewedCatalogue {
    baseline: ModelCatalog,
    catalogue: ModelCatalog,
}

impl ReviewedCatalogue {
    pub(crate) fn new(
        baseline: &ModelCatalog,
        catalogue: ModelCatalog,
    ) -> Result<Self, SetupError> {
        catalogue
            .validate()
            .map_err(|_| SetupError::InvalidCatalogue)?;
        Ok(Self {
            baseline: baseline.clone(),
            catalogue,
        })
    }

    pub(crate) fn apply(&self, agent: &mut Agent) -> Result<(), SetupError> {
        if agent.model_catalog != self.baseline {
            return Err(SetupError::Stale);
        }
        agent.model_catalog.clone_from(&self.catalogue);
        Ok(())
    }

    pub(crate) fn proposed(&self) -> &ModelCatalog {
        &self.catalogue
    }
}

/// Prefer an existing loopback address. Never dial a configured remote endpoint during setup.
pub fn local_connection(agent: &Agent) -> ProviderConnection {
    let kind = providers::ProviderKind::parse(&agent.provider_kind).unwrap_or_default();
    let mut connection = ProviderConnection {
        kind,
        ..ProviderConnection::new(format!("{}-local", kind.label()), &agent.provider_url)
    };
    if !connection.looks_local() || connection.validate().is_err() {
        connection.base_url = kind.default_url().into();
    }
    connection
}

pub fn discover(provider: &dyn Provider) -> Result<Vec<Model>, SetupError> {
    endpoint(provider)?;
    let models = model_verification::list_models(provider).map_err(|error| match error {
        VerificationError::ProviderUnavailable => SetupError::Unreachable,
        other => other.into(),
    })?;
    if models.is_empty() {
        return Err(SetupError::NoModels);
    }
    Ok(models)
}

fn endpoint(provider: &dyn Provider) -> Result<String, SetupError> {
    let url = providers::normalize_base_url(provider.base_url())
        .map_err(|_| SetupError::UnsupportedEndpoint)?;
    if providers::ProviderKind::parse(provider.kind()).is_none()
        || !ProviderConnection::new("setup", &url).looks_local()
    {
        return Err(SetupError::UnsupportedEndpoint);
    }
    Ok(url)
}

/// Send a short test with no workspace context or tools. The dispatcher applies the
/// same context and quota admission rules as an ordinary chat request.
pub fn verify(
    provider: &dyn Provider,
    baseline: &ModelCatalog,
    selected: &Model,
    ledger: &mut QuotaLedger,
    control: &StreamControl,
    now: i64,
) -> Result<LocalSetupPlan, SetupError> {
    verify_inner(
        provider,
        baseline,
        selected,
        ledger,
        control,
        now,
        SetupConfirmation::None,
    )
}

/// Explicit owner approval for the selected existing model only. A disabled
/// connection or unverifiable/cloud weights still prevent generation.
pub fn verify_with_model_confirmation(
    provider: &dyn Provider,
    baseline: &ModelCatalog,
    selected: &Model,
    ledger: &mut QuotaLedger,
    control: &StreamControl,
    now: i64,
) -> Result<LocalSetupPlan, SetupError> {
    verify_inner(
        provider,
        baseline,
        selected,
        ledger,
        control,
        now,
        SetupConfirmation::Model,
    )
}

/// Explicit approval to enable the shared local connection and selected model.
/// Other bindings and all remote permissions remain unchanged.
pub fn verify_with_connection_confirmation(
    provider: &dyn Provider,
    baseline: &ModelCatalog,
    selected: &Model,
    ledger: &mut QuotaLedger,
    control: &StreamControl,
    now: i64,
) -> Result<LocalSetupPlan, SetupError> {
    verify_inner(
        provider,
        baseline,
        selected,
        ledger,
        control,
        now,
        SetupConfirmation::Connection,
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SetupConfirmation {
    None,
    Model,
    Connection,
}

fn verify_inner(
    provider: &dyn Provider,
    baseline: &ModelCatalog,
    selected: &Model,
    ledger: &mut QuotaLedger,
    control: &StreamControl,
    now: i64,
    confirmation: SetupConfirmation,
) -> Result<LocalSetupPlan, SetupError> {
    verify_with_progress(
        provider,
        baseline,
        selected,
        ledger,
        now,
        confirmation,
        &mut Run {
            control,
            response_wait: model_verification::DEFAULT_RESPONSE_WAIT,
            progress: &mut |_| {},
        },
    )
}

pub fn verify_with_progress(
    provider: &dyn Provider,
    baseline: &ModelCatalog,
    selected: &Model,
    ledger: &mut QuotaLedger,
    now: i64,
    confirmation: SetupConfirmation,
    run: &mut Run<'_>,
) -> Result<LocalSetupPlan, SetupError> {
    model_verification::ensure_active(run.control)?;
    let url = endpoint(provider)?;
    (run.progress)(Progress::Inspecting);
    let details = model_verification::inspect_model(provider, &selected.id)?
        .filter(|details| details.local_weights)
        .ok_or(SetupError::LocalityUnknown)?;
    model_verification::ensure_active(run.control)?;
    let mut capabilities = details.capabilities;
    capabilities.extend(selected.capabilities.iter().cloned());
    capabilities.sort_unstable();
    capabilities.dedup();
    if !capabilities.is_empty()
        && !capabilities
            .iter()
            .any(|name| name == "completion" || name == "text")
    {
        return Err(SetupError::NoText);
    }

    let mut catalogue = baseline.clone();
    let kind =
        providers::ProviderKind::parse(provider.kind()).ok_or(SetupError::UnsupportedEndpoint)?;
    let (connection_id, connection_enabled) = setup_connection_id(
        &mut catalogue,
        &url,
        kind,
        confirmation == SetupConfirmation::Connection,
    )?;
    let existing = catalogue.models.iter().find(|model| {
        model.connection_id == connection_id && kind.matches_model_id(&model.model_id, &selected.id)
    });
    // A model is only "reclassified" when the reviewed setup changes something: being switched off, or
    // not established as on-device. A model this build already derives as local needs no checkbox and no
    // repair, which is the whole point of automatic locality.
    let model_reclassified = existing.is_some_and(|model| {
        !model.enabled
            || crate::model_verification::requires_remote_authorization(&catalogue, model)
    });
    if confirmation == SetupConfirmation::None
        && let Some(model) = existing
    {
        if !model.enabled {
            return Err(SetupError::Disabled);
        }
        // Without a reviewed confirmation, the setup only proceeds for a model established on this
        // computer. An unverified destination needs the owner's explicit confirmation, which is what the
        // reviewed page exists for.
        if crate::model_verification::requires_remote_authorization(&catalogue, model) {
            return Err(SetupError::RemoteBinding);
        }
    }
    let provider_model =
        existing.map_or_else(|| selected.id.clone(), |model| model.model_id.clone());
    let added = existing.is_none();
    providers::observe(
        &mut catalogue,
        &connection_id,
        &[ObservedModel {
            model_id: provider_model.clone(),
            capabilities: capabilities.iter().cloned().collect(),
            parameters: selected.parameters.clone(),
            size_bytes: selected.size,
            context_tokens: selected.context_tokens,
            digest: None,
        }],
        now,
    )
    .map_err(|_| SetupError::InvalidCatalogue)?;
    let model = catalogue
        .models
        .iter_mut()
        .find(|model| model.connection_id == connection_id && model.model_id == provider_model)
        .ok_or(SetupError::InvalidCatalogue)?;
    if added {
        model.local = true;
        model.enabled = true;
        model.price_class = Some(0);
    } else if model_reclassified {
        model.local = true;
        model.enabled = true;
    }
    // The plan is returned only after the test has established text support.
    if !model.effective_capabilities().contains(&Capability::Text) {
        model.capabilities.insert(Capability::Text);
    }
    let model_id = model.id.clone();
    let max_output = model.max_output_tokens.unwrap_or(64).min(64);
    let default_output = crate::dispatch::DEFAULT_MAX_OUTPUT_TOKENS;
    let chat_output = model
        .max_output_tokens
        .unwrap_or(default_output)
        .min(default_output);
    let order = configure_chat(&mut catalogue, &model_id);
    catalogue
        .validate()
        .map_err(|_| SetupError::InvalidCatalogue)?;
    let mut initial_chat = Requirement::text(&model_id, 40, chat_output);
    initial_chat.task = "chat".into();
    let check_chat = |ledger: &QuotaLedger| match admit(&catalogue, ledger, &initial_chat, now) {
        rc_core::admission::Admission::Admitted(_) => Ok(()),
        rc_core::admission::Admission::Refused(refusal) => {
            Err(model_verification::refusal_failure(&refusal))
        }
    };
    check_chat(ledger)?;
    model_verification::test_routed(
        provider,
        &catalogue,
        ledger,
        TestRequest {
            binding: &model_id,
            model: &provider_model,
            output: max_output,
            allow_remote: false,
            now,
        },
        run,
    )?;
    check_chat(ledger)?;
    Ok(LocalSetupPlan {
        draft: ReviewedCatalogue::new(baseline, catalogue)?,
        provider_url: url,
        selected_model: provider_model,
        capabilities,
        chat_order: order,
        model_reclassified,
        connection_enabled,
    })
}

fn setup_connection_id(
    catalogue: &mut ModelCatalog,
    url: &str,
    kind: providers::ProviderKind,
    confirm_connection: bool,
) -> Result<(String, bool), SetupError> {
    let mut matching = catalogue.connections.iter_mut().filter(|connection| {
        connection.kind == kind
            && providers::normalize_base_url(&connection.base_url).is_ok_and(|saved| saved == url)
    });
    if let Some(connection) = matching.next() {
        if matching.next().is_some() {
            return Err(SetupError::AmbiguousConnection);
        }
        let changed = !connection.enabled;
        if changed && !confirm_connection {
            return Err(SetupError::DisabledConnection);
        }
        connection.enabled = true;
        return Ok((connection.id.clone(), changed));
    }
    let id = (1..)
        .map(|n| format!("{}-local-{n}", kind.label()))
        .find(|id| {
            catalogue
                .connections
                .iter()
                .all(|connection| connection.id != *id)
        })
        .expect("a finite catalogue has a free connection id");
    catalogue.connections.push(ProviderConnection {
        kind,
        ..ProviderConnection::new(&id, url)
    });
    Ok((id, false))
}

fn configure_chat(catalogue: &mut ModelCatalog, model_id: &str) -> Vec<String> {
    let order = if let Some(chat) = catalogue
        .routes
        .iter_mut()
        .find(|route| route.task == "chat")
    {
        chat.model_ids.retain(|id| id != model_id);
        chat.model_ids.insert(0, model_id.into());
        &chat.model_ids
    } else {
        catalogue.routes.push(RoutingPreference {
            task: "chat".into(),
            model_ids: vec![model_id.into()],
            ..RoutingPreference::default()
        });
        &catalogue
            .routes
            .last()
            .expect("route just inserted")
            .model_ids
    };
    order
        .iter()
        .filter_map(|id| {
            catalogue
                .models
                .iter()
                .find(|model| model.id == *id)
                .map(|model| model.model_id.clone())
        })
        .collect()
}
