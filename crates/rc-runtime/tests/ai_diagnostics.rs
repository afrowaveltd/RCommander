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
