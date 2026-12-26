//! What the Providers view renders, derived only from configured facts (priority 7, Phase 39.2–39.3).
//!
//! A management view must never show a control that does nothing, and it must never show an
//! unsupported capability as a row of "N/A". Both rules need a decision *before* drawing, so this
//! module makes it: for one connection it says which capabilities are implemented, which are
//! configured, which are unknown, and which are unsupported — and an unsupported capability is simply
//! absent from the row.
//!
//! The facts here are the ones this build actually holds: the owner's catalogue, the encrypted
//! credential store's presence (never its content), the kind's own implemented protocols, and the
//! owner's declarations of locality, account and capacity group. Nothing is probed, so opening a view
//! never sends a request anywhere.

use rc_core::model_catalog::ModelCatalog;
use rc_core::providers::{ProviderConnection, ProviderKind};
use std::collections::BTreeMap;

/// Whether one capability can be shown at all, and in what state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    /// Implemented for this connection kind and configured well enough to use.
    Ready,
    /// Implemented, but this connection has not been configured for it.
    Unconfigured,
    /// Implemented, and this build cannot say whether it will work until something is tried.
    Unknown,
    /// Not implemented for this connection kind.
    ///
    /// A capability in this state is never rendered: an owner cannot act on a feature the
    /// application does not have.
    Unsupported,
}

impl State {
    /// True when a view should draw this capability at all.
    pub fn is_shown(self) -> bool {
        self != State::Unsupported
    }
}

/// One capability line of a provider row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CapabilityLine {
    /// Localisation key naming the capability.
    pub key: &'static str,
    pub state: State,
    /// What the application knows, in bounded words, when it knows anything.
    pub detail: Option<String>,
}

/// Where inference on this connection runs, derived from evidence rather than declared by the owner.
///
/// The four states are the shared resolver's ([`rc_core::locality::Locality`]), carried here so the view
/// draws the same fact the runtime acts on. `LocalNetwork` exists because a provider down the corridor
/// is neither on this computer nor a cloud service, and the old three-state classification had to call
/// it one of those two and be wrong either way.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Locality {
    /// Inference runs on this computer.
    Local,
    /// A provider on the owner's own network: not this computer.
    LocalNetwork,
    /// A hosted service, or an endpoint off the local network.
    Remote,
    /// Not established from the available evidence.
    Unknown,
}

impl Locality {
    /// Localisation key for the classification.
    pub fn label_key(self) -> &'static str {
        match self {
            Locality::Local => "locality.on_device",
            Locality::LocalNetwork => "locality.local_network",
            Locality::Remote => "locality.remote",
            Locality::Unknown => "locality.unknown",
        }
    }

    pub fn from_evidence(evidence: &rc_core::locality::LocalityEvidence) -> Self {
        match evidence.locality {
            rc_core::locality::Locality::OnDevice => Locality::Local,
            rc_core::locality::Locality::LocalNetwork => Locality::LocalNetwork,
            rc_core::locality::Locality::Remote => Locality::Remote,
            rc_core::locality::Locality::Unknown => Locality::Unknown,
        }
    }
}

/// Whether a credential is present for this connection.
///
/// The *presence* is shown, never the value: a view is not a place a secret appears.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Credential {
    /// This kind needs no credential.
    NotRequired,
    /// A credential is stored for this exact connection and endpoint.
    Configured,
    /// The kind needs one and none is stored.
    Missing,
}

impl Credential {
    pub fn label_key(self) -> &'static str {
        match self {
            Credential::NotRequired => "providers.credential.not_required",
            Credential::Configured => "providers.credential.configured",
            Credential::Missing => "providers.credential.missing",
        }
    }
}

/// The reviewed startup configuration one connection carries, in the words a view needs.
///
/// This is a *management* fact, not a lifecycle observation: it says what the owner approved and whether
/// they let RCommander repeat it, which is what makes the automatic startup understandable rather than
/// mysterious. It is absent until the owner has reviewed a start.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StartupSummary {
    /// The exact command line the owner reviewed.
    pub approved_command: String,
    /// True when a request may start this engine without asking again.
    pub automatic: bool,
    /// When it was approved (Unix seconds), so an old approval reads as old.
    pub approved_at: i64,
}

/// Everything the Providers view shows about one connection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProviderRow {
    pub id: String,
    /// The provider implementation's own name (`ollama`, `deepseek`, …).
    pub kind: String,
    pub base_url: String,
    pub locality: Locality,
    pub credential: Credential,
    pub enabled: bool,
    /// The owner's declared account, when one is set.
    pub account: Option<String>,
    /// The declared account or billing group, when one is set.
    pub account_group: Option<String>,
    /// The declared shared-capacity group, when one is set.
    pub quota_group: Option<String>,
    /// Models configured on this connection.
    pub models: usize,
    /// Models that are switched on.
    pub enabled_models: usize,
    /// The capabilities this view may show, in reporting order. Unsupported ones are absent.
    pub capabilities: Vec<CapabilityLine>,
    /// The reviewed startup configuration, when the owner has approved one.
    pub startup: Option<StartupSummary>,
    /// Why this connection's locality is what it is: the source, the freshness and a bounded note.
    pub locality_evidence: Option<rc_core::locality::LocalityEvidence>,
    /// What the last explicit check found about this connection's local engine, when it has one.
    ///
    /// `None` means "not asked", which is different from "not running": a view that has not probed must
    /// not claim a service is down.
    pub service: Option<crate::local_service::ServiceState>,
}

impl ProviderRow {
    /// The capability line for `key`, when this row shows it.
    pub fn capability(&self, key: &str) -> Option<&CapabilityLine> {
        self.capabilities.iter().find(|line| line.key == key)
    }

    /// True when the connection offers inference at all.
    pub fn usable(&self) -> bool {
        self.enabled && self.enabled_models > 0 && self.credential != Credential::Missing
    }
}

/// The capability keys this view uses.
pub const CAPABILITY_INFERENCE: &str = "providers.capability.inference";
pub const CAPABILITY_DISCOVERY: &str = "providers.capability.discovery";
pub const CAPABILITY_BALANCE: &str = "providers.capability.balance";
pub const CAPABILITY_CAPACITY: &str = "providers.capability.capacity";
pub const CAPABILITY_USAGE: &str = "providers.capability.usage";
pub const CAPABILITY_PRICING: &str = "providers.capability.pricing";

/// True when this kind authenticates with a stored credential.
pub fn needs_credential(kind: ProviderKind) -> bool {
    matches!(
        kind,
        ProviderKind::Strata | ProviderKind::DeepSeek | ProviderKind::OllamaCloud
    )
}

/// True when this kind documents a read-only monetary balance.
///
/// Ollama Cloud documents one (`/api/balance`), so the two hosted kinds both report a balance and the
/// local server still reports none.
pub fn documents_balance(kind: ProviderKind) -> bool {
    matches!(kind, ProviderKind::DeepSeek | ProviderKind::OllamaCloud)
}

/// True when this kind meters nothing and reports no quota.
pub fn meters_nothing(kind: ProviderKind) -> bool {
    matches!(kind, ProviderKind::Ollama)
}

/// How far one answer reaches, for ranking the models on one connection.
///
/// Unknown outranks everything: a connection with one unclassified model cannot be presented as
/// established either way.
fn reach_rank(locality: rc_core::locality::Locality) -> u8 {
    match locality {
        rc_core::locality::Locality::OnDevice => 0,
        rc_core::locality::Locality::LocalNetwork => 1,
        rc_core::locality::Locality::Remote => 2,
        rc_core::locality::Locality::Unknown => 3,
    }
}

/// Build every provider row from the catalogue and the credential store's *presence*.
///
/// `has_secret` answers whether a credential is stored for one slot; it is the only thing read from
/// the secret store, and nothing here writes to it.
pub fn rows(catalogue: &ModelCatalog, has_secret: impl Fn(&str) -> bool) -> Vec<ProviderRow> {
    rows_with_services(catalogue, has_secret, &BTreeMap::new())
}

/// The same rows, with the lifecycle state an earlier explicit check observed folded in.
///
/// `services` is keyed by connection id and is *given*, never probed: opening a management view must
/// not send a request anywhere, so a connection nobody has asked about simply has no lifecycle line.
/// A state a caller does not have stays absent instead of being guessed as "stopped".
pub fn rows_with_services(
    catalogue: &ModelCatalog,
    has_secret: impl Fn(&str) -> bool,
    services: &BTreeMap<String, crate::local_service::ServiceState>,
) -> Vec<ProviderRow> {
    catalogue
        .connections
        .iter()
        .map(|connection| {
            let mut built = row(catalogue, connection, &has_secret);
            built.service = services.get(&connection.id).cloned();
            built
        })
        .collect()
}

/// Build one row.
fn row(
    catalogue: &ModelCatalog,
    connection: &ProviderConnection,
    has_secret: &impl Fn(&str) -> bool,
) -> ProviderRow {
    let models: Vec<&rc_core::model_catalog::ModelProfile> = catalogue
        .models
        .iter()
        .filter(|model| model.connection_id == connection.id)
        .collect();
    let enabled_models = models.iter().filter(|model| model.enabled).count();
    let credential = match (
        needs_credential(connection.kind),
        connection
            .credential_slot()
            .is_some_and(|slot| has_secret(&slot)),
    ) {
        (false, _) => Credential::NotRequired,
        (true, true) => Credential::Configured,
        (true, false) => Credential::Missing,
    };
    // Locality is derived for every configured model on the connection, strongest first, and the
    // connection takes the weakest answer among them: one model that leaves the machine makes the
    // connection's *reach* remote even when the others stay here. Nothing is probed.
    let mut evidence: Vec<rc_core::locality::LocalityEvidence> = models
        .iter()
        .map(|model| rc_core::providers::model_locality(catalogue, model))
        .collect();
    if evidence.is_empty() {
        // No model yet: classify the endpoint itself, which is what a connection without a model can
        // honestly be said to reach.
        evidence.push(rc_core::locality::classify(&rc_core::locality::Facts {
            kind: connection.kind,
            base_url: &connection.base_url,
            provider_model: "",
            owner: None,
            runtime: None,
        }));
    }
    let reach = evidence
        .iter()
        .map(|one| one.locality)
        .max_by_key(|locality| reach_rank(*locality))
        .unwrap_or(rc_core::locality::Locality::Unknown);
    let explanation = evidence.iter().find(|one| one.locality == reach).cloned();
    let locality = Locality::from_evidence(&rc_core::locality::LocalityEvidence {
        locality: reach,
        ..explanation
            .clone()
            .unwrap_or_else(|| rc_core::locality::LocalityEvidence::undetermined("no models yet"))
    });
    let mut capabilities = Vec::new();
    capabilities.push(CapabilityLine {
        key: CAPABILITY_INFERENCE,
        // A switched-off connection, a missing credential and an empty model list are three
        // different situations, but the first one is hidden from the owner entirely: a connection they
        // switched off is not offered as a feature.
        state: if !connection.enabled {
            State::Unsupported
        } else if credential == Credential::Missing || enabled_models == 0 {
            State::Unconfigured
        } else {
            State::Ready
        },
        detail: None,
    });
    capabilities.push(CapabilityLine {
        key: CAPABILITY_DISCOVERY,
        // Every kind this build dials implements a listing. Whether a *remote* listing is allowed is
        // the owner's egress decision, which is a separate control and not a capability.
        state: if credential == Credential::Missing {
            State::Unconfigured
        } else {
            State::Unknown
        },
        detail: None,
    });
    capabilities.push(CapabilityLine {
        key: CAPABILITY_BALANCE,
        state: if !documents_balance(connection.kind) {
            State::Unsupported
        } else if credential == Credential::Missing {
            State::Unconfigured
        } else {
            State::Ready
        },
        detail: Some("a monetary balance, never a token allowance".to_string()),
    });
    capabilities.push(CapabilityLine {
        key: CAPABILITY_CAPACITY,
        // A percentage is only ever a provider-stated reading. A local server meters nothing, and a
        // hosted provider that states no percentage has none.
        state: if meters_nothing(connection.kind) {
            State::Unsupported
        } else if models.iter().all(|model| model.quota_ids.is_empty()) {
            State::Unconfigured
        } else {
            State::Unknown
        },
        detail: None,
    });
    capabilities.push(CapabilityLine {
        key: CAPABILITY_USAGE,
        // The application's own durable ledger books every admitted request, whatever the provider
        // states, so this is implemented for every kind.
        state: State::Ready,
        detail: None,
    });
    capabilities.push(CapabilityLine {
        key: CAPABILITY_PRICING,
        state: if models.iter().any(|model| {
            model.prices != rc_core::model_catalog::TokenPrices::default()
                || model.price_class.is_some()
        }) {
            State::Unknown
        } else {
            State::Unsupported
        },
        detail: None,
    });
    capabilities.retain(|line| line.state.is_shown());
    ProviderRow {
        id: connection.id.clone(),
        kind: connection.kind.label().to_string(),
        base_url: if connection.is_native_process() {
            connection
                .executable_path()
                .map(str::to_string)
                .unwrap_or_default()
        } else {
            connection.base_url.clone()
        },
        locality,
        credential,
        enabled: connection.enabled,
        account: connection.account.clone(),
        account_group: connection.account_group.clone(),
        quota_group: connection.quota_group.clone(),
        models: models.len(),
        enabled_models,
        capabilities,
        startup: connection.startup.as_ref().map(|startup| StartupSummary {
            approved_command: startup.approved_command.clone(),
            automatic: startup.automatic,
            approved_at: startup.approved_at,
        }),
        locality_evidence: explanation,
        // Filled by `rows_with_services`: this function derives everything it can from configuration,
        // and a lifecycle state is an observation, not a configuration fact.
        service: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rc_core::model_catalog::ModelProfile;

    const NOON: i64 = 1_795_780_800;

    fn model(id: &str, connection: &str, local: bool, enabled: bool) -> ModelProfile {
        ModelProfile {
            id: id.into(),
            connection_id: connection.into(),
            model_id: id.into(),
            enabled,
            local,
            context_tokens: Some(8_192),
            capabilities: [rc_core::model_catalog::Capability::Text]
                .into_iter()
                .collect(),
            ..ModelProfile::default()
        }
    }

    fn catalogue() -> ModelCatalog {
        ModelCatalog {
            connections: vec![
                ProviderConnection::new("local", "http://127.0.0.1:11434"),
                ProviderConnection {
                    id: "hosted".into(),
                    kind: ProviderKind::DeepSeek,
                    base_url: "https://api.deepseek.com".into(),
                    account: Some("team".into()),
                    account_group: Some("acme".into()),
                    ..ProviderConnection::default()
                },
            ],
            models: vec![
                model("tiny", "local", true, true),
                model("hosted-chat", "hosted", false, true),
            ],
            ..ModelCatalog::default()
        }
    }

    #[test]
    fn a_row_reports_what_is_configured_and_omits_what_is_not_supported() {
        let rows = super::rows(&catalogue(), |slot| slot.contains("deepseek"));
        assert_eq!(rows.len(), 2);
        let local = &rows[0];
        assert_eq!(local.kind, "ollama");
        assert_eq!(local.locality, Locality::Local);
        assert_eq!(local.credential, Credential::NotRequired);
        assert_eq!((local.models, local.enabled_models), (1, 1));
        assert!(local.usable());
        // A local server documents no balance and meters nothing: both lines are absent rather than
        // rendered as "N/A".
        assert!(local.capability(CAPABILITY_BALANCE).is_none());
        assert!(local.capability(CAPABILITY_CAPACITY).is_none());
        // Inference and the application's own usage accounting are real for it.
        assert_eq!(
            local
                .capability(CAPABILITY_INFERENCE)
                .map(|line| line.state),
            Some(State::Ready)
        );
        assert_eq!(
            local.capability(CAPABILITY_USAGE).map(|line| line.state),
            Some(State::Ready)
        );
        let hosted = &rows[1];
        assert_eq!(hosted.kind, "deepseek");
        // A hosted kind is remote whatever its address says, and its account labels are the owner's.
        assert_eq!(hosted.locality, Locality::Remote);
        assert_eq!(hosted.account.as_deref(), Some("team"));
        assert_eq!(hosted.account_group.as_deref(), Some("acme"));
        assert_eq!(hosted.credential, Credential::Configured);
        assert_eq!(
            hosted.capability(CAPABILITY_BALANCE).map(|line| line.state),
            Some(State::Ready)
        );
    }

    #[test]
    fn a_missing_credential_and_an_empty_connection_are_distinguishable_states() {
        // Without a stored credential the hosted connection cannot infer or read a balance, and the
        // view says which: "not configured", never "unsupported" and never "ready".
        let rows = super::rows(&catalogue(), |_| false);
        let hosted = &rows[1];
        assert_eq!(hosted.credential, Credential::Missing);
        assert!(!hosted.usable());
        assert_eq!(
            hosted
                .capability(CAPABILITY_INFERENCE)
                .map(|line| line.state),
            Some(State::Unconfigured)
        );
        assert_eq!(
            hosted.capability(CAPABILITY_BALANCE).map(|line| line.state),
            Some(State::Unconfigured)
        );
        // A connection with no models is unconfigured rather than broken. Its locality is derived from
        // the endpoint rather than from a missing owner classification: a loopback endpoint of a local
        // engine kind reaches this computer, which is the fact the old "not classified yet" hid.
        let empty = ModelCatalog {
            connections: vec![ProviderConnection::new("spare", "http://127.0.0.1:11435")],
            ..ModelCatalog::default()
        };
        let rows = super::rows(&empty, |_| false);
        assert_eq!(rows[0].locality, Locality::Local);
        assert!(!rows[0].usable());
        assert_eq!(
            rows[0]
                .capability(CAPABILITY_INFERENCE)
                .map(|line| line.state),
            Some(State::Unconfigured)
        );
    }

    #[test]
    fn a_disabled_connection_and_a_quota_group_reach_the_row() {
        let mut catalogue = catalogue();
        catalogue.connections[0].enabled = false;
        catalogue.connections[1].quota_group = Some("team-plan".into());
        catalogue.models[1].quota_ids = vec!["plan".into()];
        let rows = super::rows(&catalogue, |_| true);
        assert!(!rows[0].usable(), "a switched-off connection is not usable");
        assert_eq!(rows[1].quota_group.as_deref(), Some("team-plan"));
        // With a quota declared, the capacity line exists — as unknown rather than as a reading this
        // view did not take.
        assert_eq!(
            rows[1]
                .capability(CAPABILITY_CAPACITY)
                .map(|line| line.state),
            Some(State::Unknown)
        );
        // The view never takes a reading itself: asking a provider would make opening a window an
        // egress event.
        assert!(
            rows[1]
                .capability(CAPABILITY_CAPACITY)
                .and_then(|line| line.detail.clone())
                .is_none()
        );
        let _ = NOON;
    }
}
