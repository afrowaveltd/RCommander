//! Where inference actually runs, decided from evidence instead of from a checkbox.
//!
//! Until now the catalogue carried one manually set `local: bool` per model, and everything downstream
//! read `!local` as "remote". A model the application discovered itself was stored `local = false`, so
//! a genuinely local engine could be reported as a remote provider — and counted as an enabled remote
//! model in the diagnostics — until the owner found the checkbox in a settings page. This module
//! replaces that with a derived classification (owner decision, 2026-12-06: *RCommander determines
//! technical facts automatically; the user decides whether a particular disclosure is acceptable*).
//!
//! Four states, because three would force a lie:
//!
//! * [`Locality::OnDevice`] — inference runs on this computer.
//! * [`Locality::LocalNetwork`] — a provider on the owner's own network. It is *not* on this computer,
//!   which matters to any policy that requires processing here.
//! * [`Locality::Remote`] — a hosted service, or an endpoint off the local network.
//! * [`Locality::Unknown`] — the evidence is insufficient. It is never reported as remote, and never
//!   treated as local for protected content.
//!
//! The evidence is ordered, strongest first, and each step is a *different fact* rather than a
//! refinement of one:
//!
//! 1. **The provider kind is hosted by definition.** DeepSeek's API and Ollama's cloud are services
//!    this machine does not run, whatever address reaches them.
//! 2. **The provider's own cloud model marker.** An Ollama `…-cloud`/`…:cloud` model is remote
//!    inference even when the server in front of it is on loopback.
//! 3. **An owner's restriction.** "Treat this as remote" is always safe and is never overruled.
//! 4. **The provider's verified answer about its own weights.** This is the only evidence that proves
//!    *inference locality* rather than network position; a provider that says its weights are
//!    elsewhere is not on this computer even when its socket is. It also outranks a *positive* owner
//!    statement, because a statement is a decision about disclosure and the provider is the only party
//!    that can observe where the weights are.
//! 5. **An owner's positive statement**, honoured only where the endpoint is on this computer and
//!    nothing observed contradicted it.
//! 6. **The endpoint's network position**, which is weaker: loopback is on this computer, a private
//!    address is on this network, anything else is remote — and a bare host name is none of those
//!    until it is resolved, so it stays [`Locality::Unknown`].
//!
//! What this module deliberately does **not** do: read the global "remote models allowed" setting,
//! treat an authorization as a transmission, or treat a loopback proxy as proof that inference stayed
//! here. Those are separate facts and stay separate ([`crate::providers::resolve`] carries the
//! evidence, and the egress and private-data gates keep their own rules).

use crate::providers::{ProviderKind, carries_cloud_marker};

/// Where an endpoint sits on the network.
///
/// This is *not* the same fact as [`Locality`]: a loopback socket can forward inference to a hosted
/// service, and a private address can host a provider that reads the whole context into its own
/// memory. Network position is the weakest evidence in the list, which is why it is placed last.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum EndpointScope {
    /// `127.0.0.0/8`, `::1`, or the name `localhost`.
    Loopback,
    /// An address that is not loopback but is not routable over the public Internet: RFC 1918,
    /// link-local, IPv6 unique-local and IPv6 link-local.
    PrivateNetwork,
    /// A routable address.
    Public,
    /// Nothing this build can classify without resolving a name.
    ///
    /// A host name is not an address: `nas.local` may be in the next room or on another continent
    /// until it is resolved. This build does not resolve names to decide locality.
    Unresolved,
}

/// Where inference for one selected model actually runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Locality {
    /// On this computer.
    OnDevice,
    /// On the owner's own network.
    LocalNetwork,
    /// At a hosted service, or at an endpoint off the local network.
    Remote,
    /// Not established from the available evidence.
    Unknown,
}

impl Locality {
    /// Stable code used in records, settings and diagnostics.
    pub fn code(self) -> &'static str {
        match self {
            Locality::OnDevice => "on_device",
            Locality::LocalNetwork => "local_network",
            Locality::Remote => "remote",
            Locality::Unknown => "unknown",
        }
    }

    /// Localisation key for the ordinary user's status line.
    pub fn label_key(self) -> &'static str {
        match self {
            Locality::OnDevice => "locality.on_device",
            Locality::LocalNetwork => "locality.local_network",
            Locality::Remote => "locality.remote",
            Locality::Unknown => "locality.unknown",
        }
    }

    /// Localisation key for the explanatory sentence under the status.
    pub fn explanation_key(self) -> &'static str {
        match self {
            Locality::OnDevice => "locality.on_device.explain",
            Locality::LocalNetwork => "locality.local_network.explain",
            Locality::Remote => "locality.remote.explain",
            Locality::Unknown => "locality.unknown.explain",
        }
    }

    /// True only for inference this computer performs.
    ///
    /// A private-address provider is deliberately **not** local by this definition: a policy that
    /// requires processing on the current computer cannot be satisfied by a machine down the corridor.
    pub fn is_on_device(self) -> bool {
        self == Locality::OnDevice
    }

    /// True when a request would leave this computer.
    ///
    /// Unknown is not "would leave": it is not established, and callers that must not guess ask
    /// [`Self::is_established`] instead.
    pub fn leaves_this_computer(self) -> bool {
        matches!(self, Locality::Remote | Locality::LocalNetwork)
    }

    /// True when the evidence settled the question at all.
    pub fn is_established(self) -> bool {
        self != Locality::Unknown
    }
}

/// What the classification rests on, so a view can say *why* rather than only *what*.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum LocalitySource {
    /// The connection's kind is a hosted service by definition.
    HostedProvider,
    /// The provider's documented cloud model marker.
    CloudModel,
    /// The provider verified its own weights for this model.
    VerifiedLocalWeights,
    /// The provider said its weights are not on this computer.
    WeightsElsewhere,
    /// A loopback endpoint of a provider whose protocol serves its own install.
    LoopbackEndpoint,
    /// A native provider that runs its own executable process on this computer.
    NativeExecutable,
    /// A private-network endpoint.
    PrivateNetworkEndpoint,
    /// A public endpoint.
    RemoteEndpoint,
    /// An owner's explicit statement about this model.
    OwnerStatement,
    /// The owner authorized this exact request as a remote disclosure.
    ReviewedDisclosure,
    /// Nothing usable.
    Undetermined,
}

impl LocalitySource {
    /// Ordinary words for what the classification rests on, for a view.
    pub fn label_key(self) -> &'static str {
        match self {
            LocalitySource::HostedProvider => "locality.source.hosted",
            LocalitySource::CloudModel => "locality.source.cloud",
            LocalitySource::VerifiedLocalWeights => "locality.source.verified",
            LocalitySource::WeightsElsewhere => "locality.source.elsewhere",
            LocalitySource::LoopbackEndpoint => "locality.source.endpoint",
            LocalitySource::NativeExecutable => "locality.source.native",
            LocalitySource::PrivateNetworkEndpoint => "locality.source.endpoint",
            LocalitySource::RemoteEndpoint => "locality.source.endpoint",
            LocalitySource::OwnerStatement => "locality.source.statement",
            LocalitySource::ReviewedDisclosure => "locality.source.reviewed",
            LocalitySource::Undetermined => "locality.source.unknown",
        }
    }

    pub fn code(self) -> &'static str {
        match self {
            LocalitySource::HostedProvider => "hosted_provider",
            LocalitySource::CloudModel => "cloud_model",
            LocalitySource::VerifiedLocalWeights => "verified_local_weights",
            LocalitySource::WeightsElsewhere => "weights_elsewhere",
            LocalitySource::LoopbackEndpoint => "loopback_endpoint",
            LocalitySource::NativeExecutable => "native_executable",
            LocalitySource::PrivateNetworkEndpoint => "private_network_endpoint",
            LocalitySource::RemoteEndpoint => "remote_endpoint",
            LocalitySource::OwnerStatement => "owner_statement",
            LocalitySource::ReviewedDisclosure => "reviewed_disclosure",
            LocalitySource::Undetermined => "undetermined",
        }
    }
}

/// How old the strongest part of the evidence is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Freshness {
    /// Observed for this exact endpoint and model, in this session.
    Current,
    /// Observed for this endpoint and model at this time, and nothing has changed since.
    Observed { at: i64 },
    /// Nothing was observed; the classification rests on configuration alone.
    NeverObserved,
}

impl Freshness {
    /// True when a provider actually answered the question, rather than the answer following from
    /// configuration.
    ///
    /// A view uses this to distinguish "this follows from your configuration" from "the provider
    /// confirmed it", which are different claims even when they reach the same verdict.
    pub fn was_observed(self) -> bool {
        !matches!(self, Freshness::NeverObserved)
    }
}

/// What a provider itself said about one model, the strongest evidence available.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RuntimeLocality {
    /// The endpoint that answered, so an observation cannot describe a different one.
    ///
    /// A stored answer about the server at `127.0.0.1:11434` is not evidence about the server the owner
    /// configured afterwards. The comparison is made where the classification happens, so a moved
    /// endpoint falls back to configuration instead of inheriting a stale claim.
    pub endpoint: String,
    /// True when the provider reported that the model's weights are on this computer.
    pub local_weights: bool,
    /// When the observation was made.
    pub at: i64,
}

impl RuntimeLocality {
    /// True when this observation was made against `base_url`.
    pub fn describes(&self, base_url: &str) -> bool {
        same_endpoint(&self.endpoint, base_url)
    }
}

/// Compare two configured endpoints without re-resolving anything.
fn same_endpoint(left: &str, right: &str) -> bool {
    fn canonical(url: &str) -> String {
        let trimmed = url.trim().trim_end_matches('/').to_ascii_lowercase();
        match trimmed.split_once("://") {
            Some((scheme, rest)) => format!("{scheme}://{}", rest.trim_end_matches('/')),
            None => format!("http://{}", trimmed.trim_end_matches('/')),
        }
    }
    canonical(left) == canonical(right)
}

/// An owner's explicit statement about one model's locality.
///
/// Automatic detection is the default and needs no statement at all. This exists for the two cases
/// where a person knows something the evidence cannot show: a provider this build cannot classify, and a
/// model the owner wants kept out of local use. The second is the important one — an override may
/// **restrict** freely, but it may only *assert on-device inference* where the endpoint is on this
/// computer, because a statement cannot move a remote service onto the machine that is typing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OwnerLocality {
    /// The owner states that this model runs on this computer.
    OnDevice,
    /// The owner states that this model must be treated as leaving the machine.
    Remote,
}

/// The facts the resolver is allowed to use, each named so nothing is conflated.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Facts<'a> {
    pub kind: ProviderKind,
    /// The connection's endpoint, as configured.
    pub base_url: &'a str,
    /// The provider's own model identifier, not the catalogue id.
    pub provider_model: &'a str,
    /// An owner's explicit statement, when one exists.
    ///
    /// The legacy `local: bool` maps here as `Some(OnDevice)` when it is true and as `None` when it is
    /// false, because `false` was the default for every model the application discovered and never meant
    /// "remote".
    pub owner: Option<OwnerLocality>,
    /// What the provider said about this model's weights, when a probe has run.
    pub runtime: Option<RuntimeLocality>,
}

/// One classification, with the evidence it rests on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalityEvidence {
    pub locality: Locality,
    pub source: LocalitySource,
    pub freshness: Freshness,
    /// A bounded, application-owned note; never a provider body.
    pub detail: Option<String>,
}

impl LocalityEvidence {
    fn new(locality: Locality, source: LocalitySource, freshness: Freshness) -> Self {
        Self {
            locality,
            source,
            freshness,
            detail: None,
        }
    }

    fn with_detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = Some(detail.into());
        self
    }

    /// A classification that cannot be established, with the reason.
    pub fn undetermined(detail: impl Into<String>) -> Self {
        Self::new(
            Locality::Unknown,
            LocalitySource::Undetermined,
            Freshness::NeverObserved,
        )
        .with_detail(detail)
    }
}

/// The owner statement a stored model carries, from its fields.
///
/// Two sources: the legacy `local` flag, where `true` was an act and `false` was the default, and the
/// explicit override. The override wins because it is the newer and more specific statement.
pub fn owner_statement(
    legacy_local: bool,
    explicit: Option<OwnerLocality>,
) -> Option<OwnerLocality> {
    explicit.or(legacy_local.then_some(OwnerLocality::OnDevice))
}

/// The network position of a configured endpoint.
pub fn endpoint_scope(base_url: &str) -> EndpointScope {
    let Some(authority) = authority_of(base_url) else {
        return EndpointScope::Unresolved;
    };
    let Some(host) = host_of(&authority) else {
        return EndpointScope::Unresolved;
    };
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    if host == "localhost" {
        return EndpointScope::Loopback;
    }
    let Ok(address) = host.parse::<std::net::IpAddr>() else {
        // A name is not an address. Resolving it would be a network read, and a name that resolves
        // to a private address today can resolve elsewhere tomorrow.
        return EndpointScope::Unresolved;
    };
    // Canonical first, so an IPv4-mapped IPv6 address is classified by the address it really is.
    let address = address.to_canonical();
    if address.is_loopback() {
        EndpointScope::Loopback
    } else if is_private(address) {
        EndpointScope::PrivateNetwork
    } else {
        EndpointScope::Public
    }
}

/// True for addresses that are not routable over the public Internet.
fn is_private(address: std::net::IpAddr) -> bool {
    match address {
        std::net::IpAddr::V4(ipv4) => {
            let octets = ipv4.octets();
            // RFC 1918, the link-local block a machine picks when nothing else answers, and the
            // carrier-grade NAT and benchmarking blocks that are never publicly routable.
            ipv4.is_private()
                || ipv4.is_link_local()
                || octets[0] == 0
                || (octets[0] == 100 && (64..=127).contains(&octets[1]))
                || (octets[0] == 198 && (octets[1] == 18 || octets[1] == 19))
        }
        // The caller always canonicalises first, so an IPv4-mapped IPv6 address never reaches here.
        std::net::IpAddr::V6(ipv6) => {
            let first = ipv6.segments()[0];
            // Unique-local (fc00::/7) and link-local (fe80::/10).
            (first & 0xfe00) == 0xfc00 || (first & 0xffc0) == 0xfe80
        }
    }
}

/// Classify one model, from the strongest evidence available.
pub fn classify(facts: &Facts<'_>) -> LocalityEvidence {
    // 1. A hosted provider is remote whatever address reaches it: the endpoint is a door, not the
    //    computer that does the work.
    if crate::providers::ProviderConnection::new("locality", facts.base_url)
        .kind_is_hosted(facts.kind)
    {
        return LocalityEvidence::new(
            Locality::Remote,
            LocalitySource::HostedProvider,
            Freshness::NeverObserved,
        )
        .with_detail(format!("{} is a hosted provider", facts.kind.label()));
    }
    // 2. A cloud-marked model is remote even behind a loopback server: the marker is the provider's
    //    own statement about where the inference happens.
    if carries_cloud_marker(facts.provider_model) {
        return LocalityEvidence::new(
            Locality::Remote,
            LocalitySource::CloudModel,
            Freshness::NeverObserved,
        )
        .with_detail("the provider marks this model as cloud inference");
    }
    let scope = endpoint_scope(facts.base_url);
    // 3. Before anything else a person decided: a restriction. Marking a model as leaving the machine is
    //    always safe and is never talked out of it by a loopback address, so it is honoured first.
    if facts.owner == Some(OwnerLocality::Remote) {
        return LocalityEvidence::new(
            Locality::Remote,
            LocalitySource::OwnerStatement,
            Freshness::NeverObserved,
        )
        .with_detail("you classified this model as remote");
    }
    // 3a. A native executable provider launches its own local engine process; there is no
    //     network endpoint that could forward the request elsewhere.
    if facts.kind == ProviderKind::LocalMaxxer {
        return LocalityEvidence::new(
            Locality::OnDevice,
            LocalitySource::NativeExecutable,
            Freshness::NeverObserved,
        )
        .with_detail("LocalMaxxer runs as a local engine process owned by RCommander");
    }
    // 4. What the provider said about its own weights outranks network position **and** outranks a
    //    positive owner statement. Both are answers to one question — where the inference runs — and only
    //    the provider can observe it: an earlier checkbox or an explicit override is a decision about
    //    disclosure, not a measurement, and it cannot turn "my weights are elsewhere" into on-device
    //    inference. This is the direction that matters, because "on this computer" is what releases
    //    private content. An observation of a *different* endpoint is not evidence about this one and is
    //    treated as absent, so a moved endpoint falls back to what the configuration implies.
    if let Some(runtime) = facts
        .runtime
        .as_ref()
        .filter(|runtime| runtime.describes(facts.base_url))
    {
        let freshness = Freshness::Observed { at: runtime.at };
        return match (runtime.local_weights, scope) {
            (true, EndpointScope::Loopback) => LocalityEvidence::new(
                Locality::OnDevice,
                LocalitySource::VerifiedLocalWeights,
                freshness,
            ),
            // Weights on the provider's own machine, reached over the network: local *network*, not
            // this computer. The distinction matters to any policy that requires processing here.
            (true, EndpointScope::PrivateNetwork) => LocalityEvidence::new(
                Locality::LocalNetwork,
                LocalitySource::VerifiedLocalWeights,
                freshness,
            ),
            (true, _) => LocalityEvidence::new(
                Locality::Remote,
                LocalitySource::VerifiedLocalWeights,
                freshness,
            )
            .with_detail("the provider verified its weights, but the endpoint is not local"),
            // The provider says the weights are elsewhere. At a loopback address that is a forwarding
            // proxy, and where it forwards to is not something this build can see.
            (false, EndpointScope::Loopback) => LocalityEvidence::undetermined(
                "the provider reported that its weights are not on this computer",
            ),
            (false, _) => LocalityEvidence::new(
                Locality::Remote,
                LocalitySource::WeightsElsewhere,
                freshness,
            )
            .with_detail("the provider reported that its weights are not on this computer"),
        };
    }
    // 5. An owner's own statement, in the one direction that can widen: it may assert on-device inference
    //    where the endpoint is on this computer, and only where nothing observed contradicted it.
    if facts.owner == Some(OwnerLocality::OnDevice) && scope == EndpointScope::Loopback {
        return LocalityEvidence::new(
            Locality::OnDevice,
            LocalitySource::OwnerStatement,
            Freshness::NeverObserved,
        );
    }
    // 6. Network position, the weakest evidence, and only for a provider whose protocol serves its own
    //    installation. A bare loopback socket is not proof that inference stayed here, so a kind this
    //    build cannot vouch for stays Unknown rather than claiming either answer.
    match scope {
        EndpointScope::Loopback if facts.kind.serves_local_inference() => LocalityEvidence::new(
            Locality::OnDevice,
            LocalitySource::LoopbackEndpoint,
            Freshness::NeverObserved,
        ),
        EndpointScope::Loopback => LocalityEvidence::undetermined(
            "a loopback address alone does not prove local inference",
        ),
        EndpointScope::PrivateNetwork => LocalityEvidence::new(
            Locality::LocalNetwork,
            LocalitySource::PrivateNetworkEndpoint,
            Freshness::NeverObserved,
        ),
        EndpointScope::Public => LocalityEvidence::new(
            Locality::Remote,
            LocalitySource::RemoteEndpoint,
            Freshness::NeverObserved,
        ),
        EndpointScope::Unresolved => LocalityEvidence::undetermined(
            "the endpoint's host is a name this build does not resolve",
        ),
    }
}

/// The authority part of a URL, without scheme or path.
fn authority_of(base_url: &str) -> Option<String> {
    let trimmed = base_url.trim();
    let without_scheme = match trimmed.split_once("://") {
        Some((_, rest)) => rest,
        None => trimmed,
    };
    if without_scheme.is_empty() || without_scheme.starts_with('/') {
        return None;
    }
    let authority = without_scheme
        .split(['/', '?', '#'])
        .next()
        .unwrap_or_default()
        .trim();
    if authority.is_empty() || authority.contains('@') {
        return None;
    }
    Some(authority.to_string())
}

/// The bare host of an authority, without port or IPv6 brackets.
fn host_of(authority: &str) -> Option<String> {
    if let Some(rest) = authority.strip_prefix('[') {
        let (host, after) = rest.split_once(']')?;
        if host.is_empty() || (!after.is_empty() && !after.starts_with(':')) {
            return None;
        }
        return Some(host.to_string());
    }
    match authority.rsplit_once(':') {
        // A single colon with digits after it is a port; anything else is not an authority this
        // build accepts.
        Some((host, port)) if port.chars().all(|c| c.is_ascii_digit()) => Some(host.to_string()),
        Some(_) => None,
        None => Some(authority.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts<'a>(kind: ProviderKind, base_url: &'a str, model: &'a str) -> Facts<'a> {
        Facts {
            kind,
            base_url,
            provider_model: model,
            owner: None,
            runtime: None,
        }
    }

    #[test]
    fn a_local_engine_on_loopback_is_on_device_without_any_manual_classification() {
        // The defect this module exists for: a discovered Strata model used to be `local = false`
        // until the owner found a checkbox, and was reported as a remote provider.
        for (kind, url) in [
            (ProviderKind::Strata, "http://127.0.0.1:8080"),
            (ProviderKind::Strata, "http://localhost:8080/v1"),
            (ProviderKind::Ollama, "http://127.0.0.1:11434"),
            (ProviderKind::Ollama, "http://[::1]:11434"),
        ] {
            let evidence = classify(&facts(kind, url, "some-model"));
            assert_eq!(evidence.locality, Locality::OnDevice, "{url}");
            assert_eq!(evidence.source, LocalitySource::LoopbackEndpoint, "{url}");
            assert!(evidence.locality.is_on_device());
            assert!(!evidence.locality.leaves_this_computer());
        }
    }

    #[test]
    fn a_hosted_provider_is_remote_whatever_address_reaches_it() {
        // DeepSeek and Ollama Cloud are services this machine does not run. An unusual loopback
        // configuration — a tunnel, a forwarding proxy — does not make them local inference.
        for kind in [ProviderKind::DeepSeek, ProviderKind::OllamaCloud] {
            for url in [
                "https://api.deepseek.com",
                "http://127.0.0.1:8787",
                "http://192.168.1.20:8787",
            ] {
                let evidence = classify(&facts(kind, url, "deepseek-chat"));
                assert_eq!(evidence.locality, Locality::Remote, "{kind} {url}");
                assert_eq!(evidence.source, LocalitySource::HostedProvider, "{url}");
                assert!(evidence.locality.leaves_this_computer());
            }
        }
    }

    #[test]
    fn a_cloud_marked_model_is_remote_even_through_a_local_server() {
        // Both documented conventions, and the local server in front of them makes no difference.
        for model in [
            "gemma4:31b-cloud",
            "qwen3-coder:480b-cloud",
            "gpt-oss:120b-cloud",
        ] {
            for url in ["http://127.0.0.1:11434", "http://192.168.1.9:11434"] {
                let evidence = classify(&facts(ProviderKind::Ollama, url, model));
                assert_eq!(evidence.locality, Locality::Remote, "{model} {url}");
                assert_eq!(evidence.source, LocalitySource::CloudModel, "{model}");
            }
        }
        // The `:cloud` spelling is the same fact.
        assert_eq!(
            classify(&facts(
                ProviderKind::Ollama,
                "http://127.0.0.1:11434",
                "x:cloud"
            ))
            .source,
            LocalitySource::CloudModel
        );
        // An ordinary local model is not caught by the marker.
        assert_eq!(
            classify(&facts(
                ProviderKind::Ollama,
                "http://127.0.0.1:11434",
                "gemma4:31b"
            ))
            .locality,
            Locality::OnDevice
        );
    }

    #[test]
    fn a_verified_answer_outranks_network_position() {
        // The provider said its weights are on this computer: that is the strongest evidence there is.
        let verified = Facts {
            runtime: Some(RuntimeLocality {
                endpoint: "http://127.0.0.1:8080".into(),
                local_weights: true,
                at: 100,
            }),
            ..facts(ProviderKind::Strata, "http://127.0.0.1:8080", "qwen")
        };
        let evidence = classify(&verified);
        assert_eq!(evidence.locality, Locality::OnDevice);
        assert_eq!(evidence.source, LocalitySource::VerifiedLocalWeights);
        assert_eq!(evidence.freshness, Freshness::Observed { at: 100 });

        // A loopback socket whose provider says its weights are elsewhere is a forwarding proxy, and
        // where it forwards to is not something this build can see. Unknown, not remote.
        let forwarded = Facts {
            runtime: Some(RuntimeLocality {
                endpoint: "http://127.0.0.1:11434".into(),
                local_weights: false,
                at: 100,
            }),
            ..facts(ProviderKind::Ollama, "http://127.0.0.1:11434", "gemma4:31b")
        };
        let evidence = classify(&forwarded);
        assert_eq!(evidence.locality, Locality::Unknown);
        assert_eq!(evidence.source, LocalitySource::Undetermined);
        assert!(!evidence.locality.is_on_device());
        assert!(
            !evidence.locality.leaves_this_computer(),
            "unknown is not remote"
        );
    }

    #[test]
    fn a_private_address_is_local_network_and_never_on_device() {
        // A machine down the corridor is not this computer, and a policy that requires processing
        // here must not be satisfied by it.
        for url in [
            "http://192.168.1.10:11434",
            "http://10.0.0.5:8080",
            "http://172.16.4.4:8080",
            "http://169.254.10.1:8080",
            "http://[fd00::1]:8080",
            "http://[fe80::1]:8080",
        ] {
            let evidence = classify(&facts(ProviderKind::Ollama, url, "gemma4:31b"));
            assert_eq!(evidence.locality, Locality::LocalNetwork, "{url}");
            assert!(!evidence.locality.is_on_device(), "{url}");
            assert!(evidence.locality.leaves_this_computer(), "{url}");
        }
        // A LAN endpoint that says its weights are local to *it* is still local network.
        let lan = Facts {
            runtime: Some(RuntimeLocality {
                endpoint: "http://192.168.1.10:11434".into(),
                local_weights: true,
                at: 5,
            }),
            ..facts(
                ProviderKind::Ollama,
                "http://192.168.1.10:11434",
                "gemma4:31b",
            )
        };
        let evidence = classify(&lan);
        assert_eq!(evidence.locality, Locality::LocalNetwork);
        assert!(!evidence.locality.is_on_device());
    }

    #[test]
    fn a_public_endpoint_is_remote_and_a_bare_name_is_not_a_guess() {
        // A public address is remote, and the evidence says which fact decided it.
        let public = classify(&facts(
            ProviderKind::Strata,
            "http://203.0.113.10:8080",
            "model",
        ));
        assert_eq!(public.locality, Locality::Remote);
        assert_eq!(public.source, LocalitySource::RemoteEndpoint);
        // A name is not an address: this build does not resolve one to decide locality, and it will
        // not claim "remote" merely because the name is not `localhost`.
        for url in [
            "https://example.test:8080",
            "http://my-nas.local:11434",
            "http://engine:8080",
        ] {
            let evidence = classify(&facts(ProviderKind::Ollama, url, "gemma4"));
            assert_eq!(evidence.locality, Locality::Unknown, "{url}");
            assert_eq!(evidence.source, LocalitySource::Undetermined, "{url}");
            assert!(
                !evidence.locality.leaves_this_computer(),
                "unknown is not an accusation of remote inference: {url}"
            );
        }
        // And an endpoint that cannot be parsed is unknown rather than assumed local.
        assert_eq!(
            classify(&facts(ProviderKind::Ollama, "not a url", "m")).locality,
            Locality::Unknown
        );
    }

    #[test]
    fn an_earlier_manual_classification_is_legacy_information_and_never_overrides_better_evidence()
    {
        // An owner who ticked "local" is honoured where nothing stronger contradicts it …
        let legacy = Facts {
            owner: Some(OwnerLocality::OnDevice),
            ..facts(ProviderKind::Strata, "http://127.0.0.1:8080", "model")
        };
        let evidence = classify(&legacy);
        assert_eq!(evidence.locality, Locality::OnDevice);
        assert_eq!(evidence.source, LocalitySource::OwnerStatement);
        // … but a hosted kind and a cloud-marked model are stronger facts, and a stale checkbox does
        // not turn a remote service into local inference.
        let hosted = Facts {
            owner: Some(OwnerLocality::OnDevice),
            ..facts(
                ProviderKind::OllamaCloud,
                "https://ollama.com",
                "gemma4:31b-cloud",
            )
        };
        assert_eq!(classify(&hosted).locality, Locality::Remote);
        let cloud = Facts {
            owner: Some(OwnerLocality::OnDevice),
            ..facts(
                ProviderKind::Ollama,
                "http://127.0.0.1:11434",
                "gemma4:31b-cloud",
            )
        };
        assert_eq!(classify(&cloud).locality, Locality::Remote);
        // An explicit statement to the opposite effect is a *restriction*, and restrictions win: an owner
        // who says "treat this as remote" must never be talked out of it by a loopback address.
        let restricted = Facts {
            owner: Some(OwnerLocality::Remote),
            ..facts(ProviderKind::Strata, "http://127.0.0.1:8080", "qwen")
        };
        let evidence = classify(&restricted);
        assert_eq!(evidence.locality, Locality::Remote);
        assert_eq!(evidence.source, LocalitySource::OwnerStatement);
        assert!(evidence.locality.leaves_this_computer());

        // A statement cannot *widen*: claiming on-device inference for an endpoint that is not here is not
        // honoured, because a checkbox cannot move a remote service onto this computer.
        let widened = Facts {
            owner: Some(OwnerLocality::OnDevice),
            ..facts(ProviderKind::Strata, "http://203.0.113.9:8080", "qwen")
        };
        assert_eq!(classify(&widened).locality, Locality::Remote);
        let lan = Facts {
            owner: Some(OwnerLocality::OnDevice),
            ..facts(ProviderKind::Ollama, "http://192.168.1.20:11434", "gemma4")
        };
        assert_eq!(classify(&lan).locality, Locality::LocalNetwork);
        assert!(!classify(&lan).locality.is_on_device());
    }

    #[test]
    fn a_positive_owner_statement_never_overrides_the_provider_saying_its_weights_are_elsewhere() {
        // The two facts answer the same question, and only one party can actually know it. An owner who
        // once ticked "local" — or stated it explicitly — cannot turn a provider that reports its weights
        // elsewhere into on-device inference, because a statement is not an observation. This is the
        // direction that matters: "on this computer" is what releases private content, so a contradiction
        // must leave the question open and demand the ordinary authorization.
        let contradicted = Facts {
            owner: Some(OwnerLocality::OnDevice),
            runtime: Some(RuntimeLocality {
                endpoint: "http://127.0.0.1:11434".into(),
                local_weights: false,
                at: 500,
            }),
            ..facts(ProviderKind::Ollama, "http://127.0.0.1:11434", "gemma4:31b")
        };
        let evidence = classify(&contradicted);
        assert!(
            !evidence.locality.is_on_device(),
            "the owner's earlier statement must not survive the provider's own answer"
        );
        assert_eq!(evidence.locality, Locality::Unknown);
        assert_eq!(evidence.source, LocalitySource::Undetermined);
        assert!(
            !evidence.locality.leaves_this_computer(),
            "unknown is not an accusation of remote inference"
        );
        assert!(
            evidence
                .detail
                .unwrap_or_default()
                .contains("not on this computer"),
            "the reason names the contradiction"
        );
        // The same statement beside a provider that *confirms* local weights is not a contradiction: the
        // classification is then the verified one, and the evidence says which fact produced it.
        let confirmed = Facts {
            owner: Some(OwnerLocality::OnDevice),
            runtime: Some(RuntimeLocality {
                endpoint: "http://127.0.0.1:8080".into(),
                local_weights: true,
                at: 500,
            }),
            ..facts(ProviderKind::Strata, "http://127.0.0.1:8080", "qwen")
        };
        let evidence = classify(&confirmed);
        assert_eq!(evidence.locality, Locality::OnDevice);
        assert_eq!(
            evidence.source,
            LocalitySource::VerifiedLocalWeights,
            "a verified answer is reported as one, not as the owner's earlier statement"
        );
    }

    #[test]
    fn what_the_configuration_implies_and_what_the_provider_confirmed_stay_distinguishable() {
        // A settings view must be able to say "this follows from your configuration" or "the provider
        // confirmed this at 12:04" — and it must be able to say it without asking the provider anything.
        let configured = classify(&facts(
            ProviderKind::Ollama,
            "http://127.0.0.1:11434",
            "gemma4:31b",
        ));
        let confirmed = classify(&Facts {
            runtime: Some(RuntimeLocality {
                endpoint: "http://127.0.0.1:11434".into(),
                local_weights: true,
                at: 1_700_000_000,
            }),
            ..facts(ProviderKind::Ollama, "http://127.0.0.1:11434", "gemma4:31b")
        });
        // The same verdict, from different evidence — and the evidence says which.
        assert_eq!(configured.locality, confirmed.locality);
        assert_eq!(configured.source, LocalitySource::LoopbackEndpoint);
        assert_eq!(confirmed.source, LocalitySource::VerifiedLocalWeights);
        assert_eq!(configured.freshness, Freshness::NeverObserved);
        assert_eq!(
            confirmed.freshness,
            Freshness::Observed { at: 1_700_000_000 }
        );
        assert!(
            !configured.freshness.was_observed() && confirmed.freshness.was_observed(),
            "a reader can tell the two apart"
        );
    }

    #[test]
    fn an_observation_of_another_endpoint_is_not_evidence_about_this_one() {
        // The owner changed the endpoint. What the previous server answered describes the previous
        // server, so it is not silently applied to the new address — and it is not silently dropped
        // either: the classification falls back to what the current configuration implies.
        let moved = Facts {
            runtime: Some(RuntimeLocality {
                endpoint: "http://127.0.0.1:11434".into(),
                local_weights: true,
                at: 900,
            }),
            ..facts(ProviderKind::Ollama, "http://127.0.0.1:11435", "gemma4:31b")
        };
        let evidence = classify(&moved);
        assert_eq!(evidence.freshness, Freshness::NeverObserved);
        assert_eq!(
            evidence.locality,
            Locality::OnDevice,
            "the current address is still loopback"
        );
        assert_eq!(evidence.source, LocalitySource::LoopbackEndpoint);
        // The same rule in the direction that matters: a stale "weights elsewhere" cannot follow a model
        // to a new local engine, and a stale "on this computer" cannot follow it to a hosted endpoint.
        let stale_elsewhere = Facts {
            runtime: Some(RuntimeLocality {
                endpoint: "http://127.0.0.1:11434".into(),
                local_weights: false,
                at: 900,
            }),
            ..facts(ProviderKind::Ollama, "http://127.0.0.1:11435", "gemma4:31b")
        };
        assert_eq!(classify(&stale_elsewhere).locality, Locality::OnDevice);
        let stale_local = Facts {
            runtime: Some(RuntimeLocality {
                endpoint: "http://127.0.0.1:11434".into(),
                local_weights: true,
                at: 900,
            }),
            ..facts(ProviderKind::Ollama, "https://api.example.test", "gemma4")
        };
        let evidence = classify(&stale_local);
        assert!(
            !evidence.locality.is_on_device(),
            "an old local observation cannot vouch for a new hosted endpoint"
        );
    }

    #[test]
    fn every_state_names_itself_for_the_view_and_the_ordinary_user() {
        for locality in [
            Locality::OnDevice,
            Locality::LocalNetwork,
            Locality::Remote,
            Locality::Unknown,
        ] {
            assert!(locality.label_key().starts_with("locality."));
            assert!(locality.explanation_key().starts_with("locality."));
            assert!(!locality.code().is_empty());
        }
        // The two sentences an ordinary user must be able to trust.
        assert_eq!(Locality::OnDevice.label_key(), "locality.on_device");
        assert!(!Locality::Remote.is_on_device());
        assert!(!Locality::Unknown.is_established());
        assert!(Locality::OnDevice.is_established());
        assert!(Locality::LocalNetwork.is_established());
        assert!(Locality::Remote.is_established());
    }

    #[test]
    fn endpoint_scope_is_decided_from_the_address_alone() {
        assert_eq!(
            endpoint_scope("http://127.0.0.1:1"),
            EndpointScope::Loopback
        );
        assert_eq!(
            endpoint_scope("http://LOCALHOST:1"),
            EndpointScope::Loopback
        );
        assert_eq!(endpoint_scope("http://[::1]:1"), EndpointScope::Loopback);
        assert_eq!(
            endpoint_scope("http://127.5.5.5:1/v1/chat"),
            EndpointScope::Loopback
        );
        assert_eq!(
            endpoint_scope("https://192.168.0.1"),
            EndpointScope::PrivateNetwork
        );
        assert_eq!(
            endpoint_scope("http://[::ffff:127.0.0.1]:1"),
            EndpointScope::Loopback,
            "an IPv4-mapped loopback address is loopback"
        );
        assert_eq!(
            endpoint_scope("http://[::ffff:10.1.2.3]:1"),
            EndpointScope::PrivateNetwork,
            "an IPv4-mapped private address is private"
        );
        assert_eq!(
            endpoint_scope("https://api.example.com"),
            EndpointScope::Unresolved
        );
        assert_eq!(endpoint_scope("8.8.8.8:80"), EndpointScope::Public);
        assert_eq!(endpoint_scope(""), EndpointScope::Unresolved);
    }
}
