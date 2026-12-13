use rc_core::config::{Agent, McpServerConfig};
use rc_core::model_catalog::{Capability, ModelProfile};
use rc_core::providers::ProviderConnection;
use rc_core::quota::QuotaLedger;
use rc_runtime::ai_diagnostics::{Check, Probe, Probes, Repair, RepairPlan, Status, diagnose};

fn local_agent() -> Agent {
    let mut agent = Agent::default();
    agent
        .model_catalog
        .connections
        .push(ProviderConnection::new(
            "sensitive-provider-id",
            "http://127.0.0.1:11434",
        ));
    agent.model_catalog.models.push(ModelProfile {
        id: "sensitive-model-id".into(),
        connection_id: "sensitive-provider-id".into(),
        model_id: "sensitive-model-name".into(),
        enabled: true,
        local: true,
        capabilities: [Capability::Text].into_iter().collect(),
        ..ModelProfile::default()
    });
    agent
}

#[test]
fn diagnosis_is_read_only_and_keeps_raw_configuration_out_of_evidence() {
    let mut agent = local_agent();
    agent.server_token = "sensitive-bearer-token".into();
    agent.clients.push(McpServerConfig {
        name: "sensitive-peer".into(),
        command: "sensitive-command".into(),
        ..McpServerConfig::default()
    });
    let before = agent.clone();
    let mut probes = Probes::default();
    probes
        .providers
        .insert(0, Probe::Reached(vec!["sensitive-model-name".into()]));
    probes.mcp.insert(0, Probe::Reached(Some(2)));
    let ledger = QuotaLedger::new(&agent.model_catalog.quotas).unwrap();
    let diagnosis = diagnose(&agent, &probes, Some(&ledger), 100);
    assert_eq!(agent, before);
    assert_eq!(diagnosis.status(Check::Providers), Some(Status::Ok));
    assert_eq!(diagnosis.status(Check::Availability), Some(Status::Ok));
    assert_eq!(diagnosis.status(Check::McpTools), Some(Status::Ok));
    assert_eq!(diagnosis.status(Check::Limits), Some(Status::Unknown));
    assert!(!format!("{diagnosis:?}").contains("sensitive-"));
    assert_eq!(diagnosis, diagnose(&agent, &probes, Some(&ledger), 100));
}

#[test]
fn individual_and_batch_repairs_apply_only_after_review_and_preserve_policy() {
    let mut agent = local_agent();
    agent.deny_paths.push("/protected-fixture".into());
    let original = agent.clone();
    let probes = Probes::default();
    let diagnosis = diagnose(&agent, &probes, None, 100);
    assert_eq!(diagnosis.status(Check::Providers), Some(Status::Unknown));
    assert_eq!(diagnosis.repairs(), [Repair::SaveChat, Repair::AddDefault]);

    let individual = RepairPlan::prepare(&agent, &[Repair::SaveChat]).unwrap();
    let batch = RepairPlan::prepare(&agent, &diagnosis.repairs()).unwrap();
    assert_eq!(agent, original);
    individual.apply(&mut agent).unwrap();
    assert_eq!(agent.model_catalog.routes.len(), 1);
    assert!(batch.apply(&mut agent).is_err(), "stale review");
    agent = original.clone();
    batch.apply(&mut agent).unwrap();
    assert_eq!(agent.model_catalog.routes.len(), 2);
    assert_eq!(agent.model_catalog.models, original.model_catalog.models);
    assert_eq!(agent.deny_paths, original.deny_paths);
    assert!(!agent.allow_remote_models);
    let verification = diagnose(&agent, &probes, None, 100);
    assert_eq!(verification.status(Check::Chat), Some(Status::Ok));
    assert_eq!(verification.status(Check::Default), Some(Status::Ok));
    assert!(verification.repairs().is_empty());
}

#[test]
fn route_repairs_do_not_displace_a_legacy_selection_with_an_unrelated_local_model() {
    let mut agent = local_agent();
    agent.provider_url = "http://127.0.0.1:11435".into();
    agent.model = "working-legacy-selection".into();
    let report = diagnose(&agent, &Probes::default(), None, 100);
    assert!(report.repairs().is_empty());
    let chat = report
        .findings
        .iter()
        .find(|row| row.check == Check::Chat)
        .unwrap();
    assert_eq!(
        chat.evidence,
        [0, 0, 1],
        "the legacy selection remains effective"
    );
    assert!(RepairPlan::prepare(&agent, &[Repair::AddDefault]).is_err());
}

/// A model the application discovered, exactly as `observe` stores it: enabled by the owner's
/// discovery, with the legacy `local` flag left at its default and never touched.
fn discovered_model(id: &str, connection: &str, provider_model: &str) -> ModelProfile {
    ModelProfile {
        id: id.into(),
        connection_id: connection.into(),
        model_id: provider_model.into(),
        enabled: true,
        // The defect this covers: discovery writes `false`, and everything downstream used to read
        // that as "remote".
        local: false,
        capabilities: [Capability::Text].into_iter().collect(),
        ..ModelProfile::default()
    }
}

fn agent_with(connection: ProviderConnection, model: ModelProfile) -> Agent {
    let mut agent = Agent::default();
    agent.model_catalog.connections.push(connection);
    agent.model_catalog.models.push(model);
    agent
}

/// The owner's report, as a test: a genuinely local Strata model discovered with the default
/// classification must never be counted or shown as a remote model.
///
/// Both global-permission states are covered, because the defect was most visible with the permission
/// switched on: the setting was presented next to "enabled remote models: 1", which reads as "this
/// local request is shared remotely".
#[test]
fn a_discovered_local_strata_model_is_never_reported_as_remote() {
    for allow_remote in [false, true] {
        let mut agent = agent_with(
            ProviderConnection {
                id: "strata-local".into(),
                kind: rc_core::providers::ProviderKind::Strata,
                base_url: "http://127.0.0.1:8080".into(),
                ..ProviderConnection::default()
            },
            discovered_model("chosen", "strata-local", "qwen3.8-flash-next-iq3_s"),
        );
        agent.allow_remote_models = allow_remote;
        let diagnosis = diagnose(&agent, &Probes::default(), None, 100);
        let remote = diagnosis
            .findings
            .iter()
            .find(|finding| finding.check == Check::Remote)
            .expect("the remote check is always present");
        assert_eq!(
            remote.evidence[0], 0,
            "a local engine is not an enabled remote model (allow_remote={allow_remote})"
        );
        assert_eq!(
            remote.status,
            Status::Ok,
            "nothing to warn about (allow_remote={allow_remote})"
        );
        // And the permission setting is still reported, as its own fact.
        assert_eq!(
            remote.evidence[1],
            usize::from(allow_remote),
            "the permission setting is reported separately from the model's locality"
        );
    }
    // The same holds for Ollama, and for an IPv6 loopback endpoint.
    for url in ["http://127.0.0.1:11434", "http://[::1]:11434"] {
        let agent = agent_with(
            ProviderConnection {
                id: "ollama-local".into(),
                kind: rc_core::providers::ProviderKind::Ollama,
                base_url: url.into(),
                ..ProviderConnection::default()
            },
            discovered_model("tiny", "ollama-local", "tiny:1b"),
        );
        let diagnosis = diagnose(&agent, &Probes::default(), None, 100);
        let remote = diagnosis
            .findings
            .iter()
            .find(|finding| finding.check == Check::Remote)
            .expect("the remote check");
        assert_eq!(remote.evidence[0], 0, "{url}");
    }
}

/// The other half of the same contract: a model that really is remote is still counted, whatever the
/// endpoint looks like, and an unclassifiable one is said to be unverified rather than remote.
#[test]
fn hosted_cloud_and_unverified_models_are_counted_by_what_they_actually_are() {
    // A hosted provider whose address is loopback is still hosted.
    let hosted = agent_with(
        ProviderConnection {
            id: "cloud".into(),
            kind: rc_core::providers::ProviderKind::DeepSeek,
            base_url: "http://127.0.0.1:8787".into(),
            ..ProviderConnection::default()
        },
        discovered_model("deepseek", "cloud", "deepseek-chat"),
    );
    let diagnosis = diagnose(&hosted, &Probes::default(), None, 100);
    let remote = diagnosis
        .findings
        .iter()
        .find(|finding| finding.check == Check::Remote)
        .expect("the remote check");
    assert_eq!(remote.evidence[0], 1, "a hosted model is remote");
    assert_eq!(
        remote.status,
        Status::Warning,
        "an enabled remote model with the permission off is a real warning"
    );

    // A cloud-marked model through a local server is remote inference.
    let cloud = agent_with(
        ProviderConnection {
            id: "ollama-local".into(),
            kind: rc_core::providers::ProviderKind::Ollama,
            base_url: "http://127.0.0.1:11434".into(),
            ..ProviderConnection::default()
        },
        discovered_model("big", "ollama-local", "qwen3-coder:480b-cloud"),
    );
    let diagnosis = diagnose(&cloud, &Probes::default(), None, 100);
    let remote = diagnosis
        .findings
        .iter()
        .find(|finding| finding.check == Check::Remote)
        .expect("the remote check");
    assert_eq!(remote.evidence[0], 1, "a cloud-marked model is remote");

    // A host name this build does not resolve is unverified, not remote and not local.
    let named = agent_with(
        ProviderConnection {
            id: "named".into(),
            kind: rc_core::providers::ProviderKind::Ollama,
            base_url: "http://engine.lan:11434".into(),
            ..ProviderConnection::default()
        },
        discovered_model("named", "named", "gemma4:31b"),
    );
    let diagnosis = diagnose(&named, &Probes::default(), None, 100);
    let remote = diagnosis
        .findings
        .iter()
        .find(|finding| finding.check == Check::Remote)
        .expect("the remote check");
    assert_eq!(remote.evidence[0], 0, "unknown is not remote");
    assert_eq!(remote.evidence[2], 1, "and it is reported as unverified");
    assert_eq!(
        remote.status,
        Status::Unknown,
        "unknown locality is stated, not decided"
    );
}
