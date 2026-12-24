//! Headless provider compression policy profiles (CHAT.2a.3a, first slice).
//!
//! This module resolves an editable economic-compression preference for a connection from four
//! layers, in order: the connection override, the user's provider setting, the versioned factory
//! profile for the effective service, and a generic fallback. It owns no network, billing,
//! retention or model call. It also does not compress anything yet; callers use the resolved
//! profile to decide whether to evaluate economic work, and always keep the technical fit check.
//!
//! The service is a caller's classification from connection and established locality evidence —
//! a loopback URL alone is not proof of local weights. Factory updates replace only the factory
//! layer, so connection and provider overrides (including an explicit Disabled) survive.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Economic compression strength. Technical fit is checked independently at every level.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EconomicMode {
    Disabled,
    #[default]
    Light,
    Balanced,
    Aggressive,
}

impl EconomicMode {
    pub fn code(self) -> &'static str {
        match self {
            Self::Disabled => "compression.mode.disabled",
            Self::Light => "compression.mode.light",
            Self::Balanced => "compression.mode.balanced",
            Self::Aggressive => "compression.mode.aggressive",
        }
    }
}

/// The effective service used to select a factory profile.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ServiceClass {
    OllamaLocal,
    OllamaCloud,
    StrataLocal,
    LlamaCppLocal,
    DeepSeek,
    OpenAi,
    Other,
}

impl ServiceClass {
    /// The factory table from CHAT.2a.3a, evaluated for this service.
    pub fn factory(self) -> FactoryProfile {
        let mode = match self {
            ServiceClass::OllamaLocal | ServiceClass::StrataLocal | ServiceClass::LlamaCppLocal => {
                EconomicMode::Disabled
            }
            ServiceClass::OllamaCloud | ServiceClass::DeepSeek | ServiceClass::Other => {
                EconomicMode::Light
            }
            ServiceClass::OpenAi => EconomicMode::Aggressive,
        };
        FactoryProfile {
            mode,
            ..FactoryProfile::generic()
        }
    }
}

/// One layer's resolved value and where it came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Resolved<T> {
    pub value: T,
    pub source: ProfileSource,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProfileSource {
    Connection,
    Provider,
    Factory,
    Fallback,
}

impl ProfileSource {
    pub fn code(self) -> &'static str {
        match self {
            Self::Connection => "compression.source.connection",
            Self::Provider => "compression.source.provider",
            Self::Factory => "compression.source.factory",
            Self::Fallback => "compression.source.fallback",
        }
    }
}

/// The versioned factory profile for one service. All fields are concrete defaults; an update
/// replaces this layer only and never touches a connection or provider override.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FactoryProfile {
    pub mode: EconomicMode,
    /// Projected window occupancy (%) at which economic work is evaluated.
    pub trigger_percent: u8,
    /// Desired occupancy (%) after economic work; must be below the trigger.
    pub target_percent: u8,
    /// Evaluate after this many newly committed messages, besides the occupancy trigger.
    pub cadence_messages: u32,
    /// Always keep this many recent messages verbatim.
    pub recent_tail: u32,
}

impl FactoryProfile {
    pub fn generic() -> Self {
        Self {
            mode: EconomicMode::Light,
            trigger_percent: 70,
            target_percent: 50,
            cadence_messages: 10,
            recent_tail: 4,
        }
    }
}

/// A user's provider setting or one connection's override. `None` means inherit the next layer.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Overrides {
    pub mode: Option<EconomicMode>,
    pub trigger_percent: Option<u8>,
    pub target_percent: Option<u8>,
    pub cadence_messages: Option<u32>,
    pub recent_tail: Option<u32>,
}

impl Overrides {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// One field that can be reset to inherited settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Field {
    Mode,
    Trigger,
    Target,
    Cadence,
    Tail,
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum PolicyError {
    #[error("trigger occupancy must be 1..=100, got {0}")]
    TriggerRange(u8),
    #[error("target occupancy must be 1..=100, got {0}")]
    TargetRange(u8),
    #[error("target occupancy {target}% must be below trigger {trigger}%")]
    TargetNotBelowTrigger { target: u8, trigger: u8 },
    #[error("cadence must be at least one message, got {0}")]
    Cadence(u32),
    #[error("recent tail must be at most 1000 messages, got {0}")]
    Tail(u32),
}

/// The versioned compression configuration. It is pure data and serializable so a factory update
/// can be shipped without a new binary; validation happens before any candidate becomes active.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompressionConfig {
    pub version: u32,
    pub factory: BTreeMap<ServiceClass, FactoryProfile>,
    /// User provider settings, keyed by effective service (not by a specific account).
    pub providers: BTreeMap<ServiceClass, Overrides>,
    /// Stable connection IDs; two accounts on one service are independent here.
    pub connections: BTreeMap<String, Overrides>,
}

impl Default for CompressionConfig {
    fn default() -> Self {
        let factory = [
            ServiceClass::OllamaLocal,
            ServiceClass::OllamaCloud,
            ServiceClass::StrataLocal,
            ServiceClass::DeepSeek,
            ServiceClass::OpenAi,
            ServiceClass::Other,
        ]
        .into_iter()
        .map(|service| (service, service.factory()))
        .collect();
        Self {
            version: 1,
            factory,
            providers: BTreeMap::new(),
            connections: BTreeMap::new(),
        }
    }
}

impl CompressionConfig {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// Validate every factory profile and the effective value of every override.
    pub fn validate(&self) -> Result<(), PolicyError> {
        for profile in self.factory.values() {
            check(
                profile.trigger_percent,
                profile.target_percent,
                profile.cadence_messages,
                profile.recent_tail,
            )?;
        }
        for (service, overrides) in &self.providers {
            self.validate_overrides(*service, overrides)?;
        }
        for overrides in self.connections.values() {
            // The connection's service is supplied by the caller's latest classification. An
            // override is still checked against the generic valid ranges here.
            self.validate_overrides(ServiceClass::Other, overrides)?;
        }
        Ok(())
    }

    fn validate_overrides(
        &self,
        service: ServiceClass,
        overrides: &Overrides,
    ) -> Result<(), PolicyError> {
        let profile = self.resolve_values(service, "");
        check(
            overrides
                .trigger_percent
                .unwrap_or(profile.trigger_percent.value),
            overrides
                .target_percent
                .unwrap_or(profile.target_percent.value),
            overrides
                .cadence_messages
                .unwrap_or(profile.cadence_messages.value),
            overrides.recent_tail.unwrap_or(profile.recent_tail.value),
        )
    }

    fn resolve_values(&self, service: ServiceClass, connection: &str) -> ResolvedProfileValues {
        let factory = self
            .factory
            .get(&service)
            .cloned()
            .unwrap_or_else(FactoryProfile::generic);
        let connection_overrides = self.connections.get(connection);
        let provider_overrides = self.providers.get(&service);
        let mode = resolve_field(
            connection_overrides.and_then(|overrides| overrides.mode),
            provider_overrides.and_then(|overrides| overrides.mode),
            Some(factory.mode),
            EconomicMode::Light,
        );
        let trigger = resolve_field(
            connection_overrides.and_then(|overrides| overrides.trigger_percent),
            provider_overrides.and_then(|overrides| overrides.trigger_percent),
            Some(factory.trigger_percent),
            FactoryProfile::generic().trigger_percent,
        );
        let target = resolve_field(
            connection_overrides.and_then(|overrides| overrides.target_percent),
            provider_overrides.and_then(|overrides| overrides.target_percent),
            Some(factory.target_percent),
            FactoryProfile::generic().target_percent,
        );
        let cadence = resolve_field(
            connection_overrides.and_then(|overrides| overrides.cadence_messages),
            provider_overrides.and_then(|overrides| overrides.cadence_messages),
            Some(factory.cadence_messages),
            FactoryProfile::generic().cadence_messages,
        );
        let tail = resolve_field(
            connection_overrides.and_then(|overrides| overrides.recent_tail),
            provider_overrides.and_then(|overrides| overrides.recent_tail),
            Some(factory.recent_tail),
            FactoryProfile::generic().recent_tail,
        );
        ResolvedProfileValues {
            mode,
            trigger_percent: trigger,
            target_percent: target,
            cadence_messages: cadence,
            recent_tail: tail,
        }
    }

    /// Resolve one connection's effective compression profile, keeping each field's source.
    pub fn resolve(&self, service: ServiceClass, connection: &str) -> ResolvedProfile {
        let values = self.resolve_values(service, connection);
        ResolvedProfile {
            mode: values.mode,
            trigger_percent: values.trigger_percent,
            target_percent: values.target_percent,
            cadence_messages: values.cadence_messages,
            recent_tail: values.recent_tail,
        }
    }

    /// Clear one field of one connection override; the next layer now applies again.
    pub fn reset_field(&mut self, connection: &str, field: Field) -> Result<(), PolicyError> {
        if let Some(overrides) = self.connections.get_mut(connection) {
            match field {
                Field::Mode => overrides.mode = None,
                Field::Trigger => overrides.trigger_percent = None,
                Field::Target => overrides.target_percent = None,
                Field::Cadence => overrides.cadence_messages = None,
                Field::Tail => overrides.recent_tail = None,
            }
            if overrides.is_empty() {
                self.connections.remove(connection);
            }
        }
        self.validate()
    }
}

fn resolve_field<T: Copy>(
    connection: Option<T>,
    provider: Option<T>,
    factory: Option<T>,
    fallback: T,
) -> Resolved<T> {
    if let Some(value) = connection {
        return Resolved {
            value,
            source: ProfileSource::Connection,
        };
    }
    if let Some(value) = provider {
        return Resolved {
            value,
            source: ProfileSource::Provider,
        };
    }
    if let Some(value) = factory {
        return Resolved {
            value,
            source: ProfileSource::Factory,
        };
    }
    Resolved {
        value: fallback,
        source: ProfileSource::Fallback,
    }
}

#[derive(Clone, Copy, Debug)]
struct ResolvedProfileValues {
    mode: Resolved<EconomicMode>,
    trigger_percent: Resolved<u8>,
    target_percent: Resolved<u8>,
    cadence_messages: Resolved<u32>,
    recent_tail: Resolved<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResolvedProfile {
    pub mode: Resolved<EconomicMode>,
    pub trigger_percent: Resolved<u8>,
    pub target_percent: Resolved<u8>,
    pub cadence_messages: Resolved<u32>,
    pub recent_tail: Resolved<u32>,
}

impl ResolvedProfile {
    pub fn values(&self) -> (EconomicMode, u8, u8, u32, u32) {
        (
            self.mode.value,
            self.trigger_percent.value,
            self.target_percent.value,
            self.cadence_messages.value,
            self.recent_tail.value,
        )
    }
}

fn check(trigger: u8, target: u8, cadence: u32, tail: u32) -> Result<(), PolicyError> {
    if !(1..=100).contains(&trigger) {
        return Err(PolicyError::TriggerRange(trigger));
    }
    if !(1..=100).contains(&target) {
        return Err(PolicyError::TargetRange(target));
    }
    if target >= trigger {
        return Err(PolicyError::TargetNotBelowTrigger { target, trigger });
    }
    if cadence == 0 {
        return Err(PolicyError::Cadence(cadence));
    }
    if tail > 1000 {
        return Err(PolicyError::Tail(tail));
    }
    Ok(())
}

/// Why an economic-compression evaluation was triggered. Technical fit is independent: a
/// Disabled profile never skips the mandatory fit check, it only skips optional economic work.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompressionTrigger {
    Disabled,
    BelowThreshold,
    Occupancy,
    Cadence,
}

impl CompressionTrigger {
    pub fn code(self) -> &'static str {
        match self {
            Self::Disabled => "compression.trigger.disabled",
            Self::BelowThreshold => "compression.trigger.below",
            Self::Occupancy => "compression.trigger.occupancy",
            Self::Cadence => "compression.trigger.cadence",
        }
    }
}

/// Decide whether optional economic compression should be evaluated before dispatch.
///
/// `occupancy_percent` is the projected request's occupancy of the real binding window, rounded
/// up. The occupancy trigger fires at or above `trigger_percent`; the cadence trigger fires at or
/// above `cadence_messages`. An explicit Disabled profile never fires. The caller still runs the
/// technical fit check and keeps the exact source history regardless of this answer.
pub fn evaluate_compression(
    profile: &ResolvedProfile,
    occupancy_percent: u8,
    new_messages: u32,
) -> CompressionTrigger {
    if profile.mode.value == EconomicMode::Disabled {
        return CompressionTrigger::Disabled;
    }
    if occupancy_percent >= profile.trigger_percent.value {
        return CompressionTrigger::Occupancy;
    }
    if new_messages >= profile.cadence_messages.value {
        return CompressionTrigger::Cadence;
    }
    CompressionTrigger::BelowThreshold
}

/// Occupancy of a window in whole percent, rounded up so an exact threshold is never missed.
pub fn occupancy_percent(occupied: u64, window: u64) -> u8 {
    if window == 0 {
        return 100;
    }
    let percent = occupied.saturating_mul(100);
    percent.div_ceil(window).min(255) as u8
}

/// The active and last valid configuration, so an invalid factory update can be refused and a
/// prior valid state can be restored without losing the connection/provider overrides.
#[derive(Clone, Debug)]
pub struct CompressionPolicy {
    active: CompressionConfig,
    last_valid: CompressionConfig,
}

impl CompressionPolicy {
    pub fn new(config: CompressionConfig) -> Result<Self, PolicyError> {
        config.validate()?;
        Ok(Self {
            last_valid: config.clone(),
            active: config,
        })
    }

    pub fn config(&self) -> &CompressionConfig {
        &self.active
    }

    /// Replace only the factory layer and version. Connection and provider overrides survive even
    /// when a field they override equals the old default.
    pub fn update_factory(
        &mut self,
        version: u32,
        factory: BTreeMap<ServiceClass, FactoryProfile>,
    ) -> Result<(), PolicyError> {
        let mut candidate = self.active.clone();
        candidate.version = version;
        candidate.factory = factory;
        candidate.validate()?;
        self.last_valid = self.active.clone();
        self.active = candidate;
        Ok(())
    }

    /// Restore the previous valid configuration. A no-op returns the same active state.
    pub fn rollback(&mut self) {
        std::mem::swap(&mut self.active, &mut self.last_valid);
    }

    pub fn resolve(&self, service: ServiceClass, connection: &str) -> ResolvedProfile {
        self.active.resolve(service, connection)
    }

    pub fn reset_field(&mut self, connection: &str, field: Field) -> Result<(), PolicyError> {
        self.active.reset_field(connection, field)
    }
}

impl Default for CompressionPolicy {
    fn default() -> Self {
        Self::new(CompressionConfig::default()).expect("the default policy is valid")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config_with_provider(service: ServiceClass, overrides: Overrides) -> CompressionConfig {
        let mut config = CompressionConfig::default();
        config.providers.insert(service, overrides);
        config
    }

    #[test]
    fn the_factory_table_matches_the_six_services() {
        let config = CompressionConfig::default();
        for (service, expected) in [
            (ServiceClass::OllamaLocal, EconomicMode::Disabled),
            (ServiceClass::OllamaCloud, EconomicMode::Light),
            (ServiceClass::StrataLocal, EconomicMode::Disabled),
            (ServiceClass::DeepSeek, EconomicMode::Light),
            (ServiceClass::OpenAi, EconomicMode::Aggressive),
            (ServiceClass::Other, EconomicMode::Light),
        ] {
            let resolved = config.resolve(service, "c");
            assert_eq!(resolved.mode.value, expected, "{service:?}");
            assert_eq!(resolved.mode.source, ProfileSource::Factory);
        }
        assert_eq!(
            config.resolve(ServiceClass::OpenAi, "c").values(),
            (EconomicMode::Aggressive, 70, 50, 10, 4)
        );
    }

    #[test]
    fn connection_beats_provider_and_provider_beats_factory() {
        let config = config_with_provider(
            ServiceClass::DeepSeek,
            Overrides {
                mode: Some(EconomicMode::Balanced),
                trigger_percent: Some(80),
                ..Overrides::default()
            },
        );
        let mut config = config;
        config.connections.insert(
            "account-a".into(),
            Overrides {
                mode: Some(EconomicMode::Aggressive),
                ..Overrides::default()
            },
        );
        let a = config.resolve(ServiceClass::DeepSeek, "account-a");
        assert_eq!(a.mode.value, EconomicMode::Aggressive);
        assert_eq!(a.mode.source, ProfileSource::Connection);
        assert_eq!(a.trigger_percent.value, 80);
        assert_eq!(a.trigger_percent.source, ProfileSource::Provider);
        assert_eq!(a.target_percent.value, 50);
        assert_eq!(a.target_percent.source, ProfileSource::Factory);
    }

    #[test]
    fn two_accounts_on_one_service_have_independent_overrides() {
        let mut config = CompressionConfig::default();
        config.connections.insert(
            "account-a".into(),
            Overrides {
                mode: Some(EconomicMode::Balanced),
                ..Overrides::default()
            },
        );
        config.connections.insert(
            "account-b".into(),
            Overrides {
                recent_tail: Some(8),
                ..Overrides::default()
            },
        );
        assert_eq!(
            config
                .resolve(ServiceClass::DeepSeek, "account-a")
                .mode
                .value,
            EconomicMode::Balanced
        );
        assert_eq!(
            config
                .resolve(ServiceClass::DeepSeek, "account-b")
                .mode
                .value,
            EconomicMode::Light
        );
        assert_eq!(
            config
                .resolve(ServiceClass::DeepSeek, "account-b")
                .recent_tail
                .value,
            8
        );
    }

    #[test]
    fn an_explicit_disabled_survives_a_factory_update_of_an_inherited_field() {
        let mut config = config_with_provider(
            ServiceClass::OllamaCloud,
            Overrides {
                mode: Some(EconomicMode::Disabled),
                ..Overrides::default()
            },
        );
        config.connections.insert(
            "alias".into(),
            Overrides {
                trigger_percent: Some(60),
                ..Overrides::default()
            },
        );
        let mut policy = CompressionPolicy::new(config).unwrap();
        let mut factory = policy.config().factory.clone();
        factory.get_mut(&ServiceClass::OllamaCloud).unwrap().mode = EconomicMode::Aggressive;
        policy.update_factory(2, factory).unwrap();
        let resolved = policy.resolve(ServiceClass::OllamaCloud, "alias");
        assert_eq!(resolved.mode.value, EconomicMode::Disabled);
        assert_eq!(resolved.mode.source, ProfileSource::Provider);
        assert_eq!(resolved.trigger_percent.value, 60);
        assert_eq!(resolved.trigger_percent.source, ProfileSource::Connection);
        assert_eq!(resolved.target_percent.value, 50);
        assert_eq!(resolved.target_percent.source, ProfileSource::Factory);
    }

    #[test]
    fn resetting_one_field_returns_to_the_inherited_source() {
        let mut config = CompressionConfig::default();
        config.connections.insert(
            "alias".into(),
            Overrides {
                mode: Some(EconomicMode::Aggressive),
                recent_tail: Some(9),
                ..Overrides::default()
            },
        );
        let mut policy = CompressionPolicy::new(config).unwrap();
        policy
            .reset_field("alias", Field::Mode)
            .expect("valid reset");
        let resolved = policy.resolve(ServiceClass::OllamaCloud, "alias");
        assert_eq!(resolved.mode.value, EconomicMode::Light);
        assert_eq!(resolved.mode.source, ProfileSource::Factory);
        assert_eq!(resolved.recent_tail.value, 9);
        assert_eq!(resolved.recent_tail.source, ProfileSource::Connection);
    }

    #[test]
    fn an_invalid_factory_update_is_refused_and_rollback_restores_the_last_valid_one() {
        let mut policy = CompressionPolicy::default();
        let mut factory = policy.config().factory.clone();
        let openai = factory.get_mut(&ServiceClass::OpenAi).unwrap();
        openai.trigger_percent = 40;
        openai.target_percent = 50;
        assert_eq!(
            policy.update_factory(2, factory),
            Err(PolicyError::TargetNotBelowTrigger {
                target: 50,
                trigger: 40
            })
        );
        assert_eq!(
            policy.config().version,
            1,
            "the failed update changed nothing"
        );

        let mut next = policy.config().factory.clone();
        next.get_mut(&ServiceClass::DeepSeek).unwrap().mode = EconomicMode::Balanced;
        policy.update_factory(2, next).unwrap();
        assert_eq!(
            policy.resolve(ServiceClass::DeepSeek, "c").mode.value,
            EconomicMode::Balanced
        );
        policy.rollback();
        assert_eq!(policy.config().version, 1);
        assert_eq!(
            policy.resolve(ServiceClass::DeepSeek, "c").mode.value,
            EconomicMode::Light
        );
    }

    #[test]
    fn validation_rejects_bad_boundaries() {
        let mut policy = CompressionPolicy::default();
        for (trigger, target, cadence, tail, expected) in [
            (0, 50, 10, 4, PolicyError::TriggerRange(0)),
            (70, 0, 10, 4, PolicyError::TargetRange(0)),
            (
                70,
                70,
                10,
                4,
                PolicyError::TargetNotBelowTrigger {
                    target: 70,
                    trigger: 70,
                },
            ),
            (70, 50, 0, 4, PolicyError::Cadence(0)),
            (70, 50, 10, 1001, PolicyError::Tail(1001)),
        ] {
            let mut factory = policy.config().factory.clone();
            let profile = factory.get_mut(&ServiceClass::Other).unwrap();
            profile.trigger_percent = trigger;
            profile.target_percent = target;
            profile.cadence_messages = cadence;
            profile.recent_tail = tail;
            assert_eq!(policy.update_factory(2, factory), Err(expected));
        }
        assert_eq!(policy.config().version, 1);
    }

    #[test]
    fn a_profile_round_trips_through_json_without_gaining_authority() {
        let mut config = CompressionConfig::default();
        config.providers.insert(
            ServiceClass::DeepSeek,
            Overrides {
                mode: Some(EconomicMode::Disabled),
                ..Overrides::default()
            },
        );
        let encoded = serde_json::to_string(&config).unwrap();
        assert!(!encoded.contains("api_key"));
        let decoded: CompressionConfig = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, config);
        assert_eq!(
            decoded.resolve(ServiceClass::DeepSeek, "c").mode.value,
            EconomicMode::Disabled
        );
    }
}

/// Technical context-capacity policy, independent of the provider's economic-compression profile.
///
/// Defaults are enabled, 90% trigger and 60% target. The threshold is a safe
/// compression opportunity, not a provider maximum: a complete source that fits
/// with its required reserves is never split solely because inserting it crosses it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TechnicalCompressionSettings {
    pub enabled: bool,
    pub trigger_percent: u8,
    pub target_percent: u8,
}

impl Default for TechnicalCompressionSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            trigger_percent: 90,
            target_percent: 60,
        }
    }
}

impl TechnicalCompressionSettings {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    pub fn validate(&self) -> Result<(), TechnicalCompressionError> {
        if !(1..=100).contains(&self.trigger_percent) {
            return Err(TechnicalCompressionError::TriggerRange(
                self.trigger_percent,
            ));
        }
        if !(1..=100).contains(&self.target_percent) {
            return Err(TechnicalCompressionError::TargetRange(self.target_percent));
        }
        if self.target_percent >= self.trigger_percent {
            return Err(TechnicalCompressionError::TargetNotBelowTrigger {
                target: self.target_percent,
                trigger: self.trigger_percent,
            });
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum TechnicalCompressionError {
    #[error("technical trigger occupancy must be 1..=100, got {0}")]
    TriggerRange(u8),
    #[error("technical target occupancy must be 1..=100, got {0}")]
    TargetRange(u8),
    #[error("technical target occupancy {target}% must be below trigger {trigger}%")]
    TargetNotBelowTrigger { target: u8, trigger: u8 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TechnicalCompressionTrigger {
    /// Projected occupancy reached the configured trigger percentage.
    Occupancy,
    /// The next request would exceed the actual provider window.
    PredictiveOverflow,
}

impl TechnicalCompressionTrigger {
    pub fn code(self) -> &'static str {
        match self {
            Self::Occupancy => "context.technical.trigger.occupancy",
            Self::PredictiveOverflow => "context.technical.trigger.overflow",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TechnicalCompressionOutcome {
    Disabled,
    BelowThreshold,
    Compress {
        trigger: TechnicalCompressionTrigger,
        trigger_percent: u8,
        target_percent: u8,
        current_percent: u8,
        projected_percent: u8,
    },
}

/// Decide whether the next request should first compress older history.
///
/// `current_tokens` is the current working context occupancy in the same unit as
/// `window`; `additional_tokens` is the projected new request/document addition.
/// Compression preserves the current source and mandatory evidence; callers must
/// never split a whole source that fits the actual window with its reserves.
pub fn evaluate_technical_compression(
    settings: &TechnicalCompressionSettings,
    current_tokens: u64,
    additional_tokens: u64,
    window: u64,
) -> TechnicalCompressionOutcome {
    if !settings.enabled {
        return TechnicalCompressionOutcome::Disabled;
    }
    let current_percent = occupancy_percent(current_tokens, window);
    let projected = current_tokens.saturating_add(additional_tokens);
    let projected_percent = occupancy_percent(projected, window);
    let trigger = if window == 0 || projected > window {
        TechnicalCompressionTrigger::PredictiveOverflow
    } else if projected_percent >= settings.trigger_percent {
        TechnicalCompressionTrigger::Occupancy
    } else {
        return TechnicalCompressionOutcome::BelowThreshold;
    };
    TechnicalCompressionOutcome::Compress {
        trigger,
        trigger_percent: settings.trigger_percent,
        target_percent: settings.target_percent,
        current_percent,
        projected_percent,
    }
}

#[cfg(test)]
mod decision_tests {
    use super::*;

    #[test]
    fn disabled_never_triggers_even_above_both_thresholds() {
        let config = CompressionConfig::default();
        let profile = config.resolve(ServiceClass::OllamaLocal, "local");
        assert_eq!(
            evaluate_compression(&profile, 99, 100),
            CompressionTrigger::Disabled
        );
    }

    #[test]
    fn occupancy_and_cadence_trigger_at_their_exact_boundaries() {
        let profile = CompressionConfig::default().resolve(ServiceClass::DeepSeek, "api");
        assert_eq!(profile.mode.value, EconomicMode::Light);
        assert_eq!(
            evaluate_compression(&profile, 69, 9),
            CompressionTrigger::BelowThreshold
        );
        assert_eq!(
            evaluate_compression(&profile, 70, 0),
            CompressionTrigger::Occupancy
        );
        assert_eq!(
            evaluate_compression(&profile, 10, 10),
            CompressionTrigger::Cadence
        );
        assert_eq!(
            evaluate_compression(&profile, 10, 9),
            CompressionTrigger::BelowThreshold
        );
    }

    #[test]
    fn occupancy_is_rounded_up_and_a_zero_window_is_never_free() {
        assert_eq!(occupancy_percent(0, 100), 0);
        assert_eq!(occupancy_percent(1, 100), 1);
        assert_eq!(occupancy_percent(701, 1000), 71);
        assert_eq!(occupancy_percent(700, 1000), 70);
        assert_eq!(occupancy_percent(1, 0), 100);
    }

    #[test]
    fn an_override_can_disable_or_retune_the_trigger_transparently() {
        let mut config = CompressionConfig::default();
        config.connections.insert(
            "account-a".into(),
            Overrides {
                mode: Some(EconomicMode::Disabled),
                trigger_percent: Some(90),
                ..Overrides::default()
            },
        );
        let a = config.resolve(ServiceClass::OllamaCloud, "account-a");
        assert_eq!(
            evaluate_compression(&a, 99, 100),
            CompressionTrigger::Disabled
        );
        assert_eq!(a.trigger_percent.source, ProfileSource::Connection);
        let b = config.resolve(ServiceClass::OllamaCloud, "account-b");
        assert_eq!(
            evaluate_compression(&b, 70, 0),
            CompressionTrigger::Occupancy
        );
        assert_eq!(b.trigger_percent.source, ProfileSource::Factory);
    }
}

#[cfg(test)]
mod technical_tests {
    use super::*;

    #[test]
    fn technical_defaults_are_enabled_90_to_60_and_validate_ranges() {
        let defaults = TechnicalCompressionSettings::default();
        assert!(defaults.enabled);
        assert_eq!(defaults.trigger_percent, 90);
        assert_eq!(defaults.target_percent, 60);
        assert!(defaults.validate().is_ok());
        assert!(defaults.is_default());
        let invalid = TechnicalCompressionSettings {
            enabled: true,
            trigger_percent: 60,
            target_percent: 60,
        };
        assert_eq!(
            invalid.validate(),
            Err(TechnicalCompressionError::TargetNotBelowTrigger {
                target: 60,
                trigger: 60
            })
        );
    }

    #[test]
    fn technical_threshold_89_90_above_and_predictive_overflow_are_exact() {
        let settings = TechnicalCompressionSettings::default();
        assert_eq!(
            evaluate_technical_compression(&settings, 890, 0, 1000),
            TechnicalCompressionOutcome::BelowThreshold
        );
        assert!(matches!(
            evaluate_technical_compression(&settings, 900, 0, 1000),
            TechnicalCompressionOutcome::Compress {
                trigger: TechnicalCompressionTrigger::Occupancy,
                ..
            }
        ));
        assert!(matches!(
            evaluate_technical_compression(&settings, 901, 0, 1000),
            TechnicalCompressionOutcome::Compress {
                trigger: TechnicalCompressionTrigger::Occupancy,
                ..
            }
        ));
        // Current 65% + next document 40% exceeds the window even below 90% now.
        assert!(matches!(
            evaluate_technical_compression(&settings, 650, 400, 1000),
            TechnicalCompressionOutcome::Compress {
                trigger: TechnicalCompressionTrigger::PredictiveOverflow,
                ..
            }
        ));
        let disabled = TechnicalCompressionSettings {
            enabled: false,
            ..settings
        };
        assert_eq!(
            evaluate_technical_compression(&disabled, 999, 500, 1000),
            TechnicalCompressionOutcome::Disabled
        );
    }

    #[test]
    fn economic_disabled_does_not_disable_technical_protection() {
        let mut config = CompressionConfig::default();
        config.connections.insert(
            "local".into(),
            Overrides {
                mode: Some(EconomicMode::Disabled),
                ..Overrides::default()
            },
        );
        let profile = config.resolve(ServiceClass::OllamaCloud, "local");
        assert_eq!(
            evaluate_compression(&profile, 99, 0),
            CompressionTrigger::Disabled
        );
        assert!(matches!(
            evaluate_technical_compression(&TechnicalCompressionSettings::default(), 920, 0, 1000),
            TechnicalCompressionOutcome::Compress { .. }
        ));
    }
}
