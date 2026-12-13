//! Read-only AI environment checks and reviewed configuration repairs.
//!
//! Probes supply evidence without running model generation. Findings contain only
//! fixed categories and counts, so the same report can be shared without exporting
//! endpoints, names, commands, credentials or remote error bodies.

use crate::ai_setup::{ReviewedCatalogue, SetupError};
use rc_core::ai_configuration::{
    effective_chat_catalogue, migrate_legacy_catalogue, uses_routed_chat,
};
use rc_core::config::Agent;
use rc_core::model_catalog::{Capability, ModelCatalog, RoutingPreference};
use rc_core::quota::{QuotaLedger, Remaining};
use rc_core::routing::is_local_chat_candidate;
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Ok,
    Warning,
    Error,
    Unknown,
    NotConfigured,
}

impl Status {
    pub fn key(self) -> &'static str {
        match self {
            Self::Ok => "ai.diag.status.ok",
            Self::Warning => "ai.diag.status.warning",
            Self::Error => "ai.diag.status.error",
            Self::Unknown => "ai.diag.status.unknown",
            Self::NotConfigured => "ai.diag.status.not_configured",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Check {
    Providers,
    Discovery,
    Availability,
    Legacy,
    Catalogue,
    Chat,
    Default,
    Enabled,
    Capabilities,
    Limits,
    Ledger,
    Quotas,
    Remote,
    McpConnectivity,
    McpTools,
}

impl Check {
    pub fn name(self) -> &'static str {
        match self {
            Self::Providers => "providers",
            Self::Discovery => "discovery",
            Self::Availability => "availability",
            Self::Legacy => "legacy",
            Self::Catalogue => "catalogue",
            Self::Chat => "chat",
            Self::Default => "default",
            Self::Enabled => "enabled",
            Self::Capabilities => "capabilities",
            Self::Limits => "limits",
            Self::Ledger => "ledger",
            Self::Quotas => "quotas",
            Self::Remote => "remote",
            Self::McpConnectivity => "mcp_connectivity",
            Self::McpTools => "mcp_tools",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Probe<T> {
    #[default]
    Unchecked,
    Failed,
    Reached(T),
}

#[derive(Default)]
pub struct Probes {
    /// Indexed in the same order as the saved connections and MCP clients.
    pub providers: BTreeMap<usize, Probe<Vec<String>>>,
    pub legacy: Probe<Vec<String>>,
    /// A successful handshake can still leave tool enumeration unavailable.
    pub mcp: BTreeMap<usize, Probe<Option<usize>>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Repair {
    MigrateLegacy,
    SaveChat,
    AddDefault,
}

impl Repair {
    pub fn key(self) -> &'static str {
        match self {
            Self::MigrateLegacy => "ai.diag.repair.migrate",
            Self::SaveChat => "ai.diag.repair.chat",
            Self::AddDefault => "ai.diag.repair.default",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Finding {
    pub check: Check,
    pub status: Status,
    pub evidence: [usize; 3],
    pub repair: Option<Repair>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Diagnosis {
    pub findings: Vec<Finding>,
}

impl Diagnosis {
    pub fn status(&self, check: Check) -> Option<Status> {
        self.findings
            .iter()
            .find(|finding| finding.check == check)
            .map(|finding| finding.status)
    }

    pub fn repairs(&self) -> Vec<Repair> {
        self.findings
            .iter()
            .filter_map(|finding| finding.repair)
            .collect()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RepairPlan {
    pub repairs: Vec<Repair>,
    draft: ReviewedCatalogue,
}

impl RepairPlan {
    pub fn prepare(agent: &Agent, repairs: &[Repair]) -> Result<Self, SetupError> {
        let mut proposal = agent.clone();
        for &repair in repairs {
            proposal.model_catalog =
                repair_catalogue(&proposal, repair).ok_or(SetupError::Stale)?;
        }
        Ok(Self {
            repairs: repairs.to_vec(),
            draft: ReviewedCatalogue::new(&agent.model_catalog, proposal.model_catalog)?,
        })
    }

    pub fn apply(&self, agent: &mut Agent) -> Result<(), SetupError> {
        // Recompute before applying so edits to legacy settings also invalidate its repair.
        let current = Self::prepare(agent, &self.repairs)?;
        if current != *self {
            return Err(SetupError::Stale);
        }
        self.draft.apply(agent)
    }

    /// Models shown to the owner in Review. The sanitized findings do not include them.
    pub fn model_order(&self, repair: Repair) -> Vec<&str> {
        let catalog = self.draft.proposed();
        let task = match repair {
            Repair::MigrateLegacy | Repair::SaveChat => "chat",
            Repair::AddDefault => "default",
        };
        catalog
            .routes
            .iter()
            .find(|route| route.task == task)
            .into_iter()
            .flat_map(|route| route.model_ids.iter())
            .filter_map(|id| catalog.models.iter().find(|model| model.id == *id))
            .map(|model| model.model_id.as_str())
            .collect()
    }
}

fn repair_catalogue(agent: &Agent, repair: Repair) -> Option<ModelCatalog> {
    let catalog = &agent.model_catalog;
    if repair != Repair::MigrateLegacy && !agent.model.trim().is_empty() && !uses_routed_chat(agent)
    {
        return None;
    }
    match repair {
        Repair::MigrateLegacy => migrate_legacy_catalogue(agent),
        Repair::SaveChat => {
            let effective = effective_chat_catalogue(agent, catalog);
            (effective != *catalog).then_some(effective)
        }
        Repair::AddDefault => {
            if catalog.routes.iter().any(|route| route.task == "default") {
                return None;
            }
            let model = catalog
                .models
                .iter()
                .find(|model| is_local_chat_candidate(catalog, model))?;
            let mut draft = catalog.clone();
            draft.routes.push(RoutingPreference {
                task: "default".into(),
                model_ids: vec![model.id.clone()],
                ..RoutingPreference::default()
            });
            Some(draft)
        }
    }
}

pub fn diagnose(
    agent: &Agent,
    probes: &Probes,
    ledger: Option<&QuotaLedger>,
    now: i64,
) -> Diagnosis {
    let mut findings = Vec::new();
    let mut add = |check, status, evidence, suggestion: Option<Repair>| {
        let repair = suggestion.filter(|repair| {
            repair_catalogue(agent, *repair).is_some_and(|draft| draft.validate().is_ok())
        });
        findings.push(Finding {
            check,
            status,
            evidence,
            repair,
        });
    };
    let catalog = &agent.model_catalog;
    let legacy_selected = usize::from(!agent.model.trim().is_empty());
    let legacy_mode = !uses_routed_chat(agent);
    let legacy_provider = legacy_mode && !agent.provider_url.trim().is_empty();
    let active_models = catalog.models.iter().filter(|model| model.enabled).count();
    let migratable = migrate_legacy_catalogue(agent).is_some();
    let legacy_status = if legacy_selected == 0 {
        Status::NotConfigured
    } else if legacy_mode
        && (rc_core::providers::ProviderKind::parse(&agent.provider_kind).is_none()
            || rc_core::providers::normalize_base_url(&agent.provider_url).is_err())
    {
        Status::Error
    } else if migratable {
        Status::Warning
    } else {
        Status::Ok
    };
    add(
        Check::Legacy,
        legacy_status,
        [
            legacy_selected,
            usize::from(legacy_mode && legacy_selected > 0),
            usize::from(migratable),
        ],
        Some(Repair::MigrateLegacy),
    );
    let validation = if catalog.is_empty() {
        Status::NotConfigured
    } else if catalog.validate().is_ok() {
        Status::Ok
    } else {
        Status::Error
    };
    add(
        Check::Catalogue,
        validation,
        [
            catalog.connections.len(),
            catalog.models.len(),
            catalog.routes.len(),
        ],
        None,
    );

    for (check, task, repair) in [
        (Check::Chat, "chat", Repair::SaveChat),
        (Check::Default, "default", Repair::AddDefault),
    ] {
        let saved = catalog.routes.iter().find(|route| route.task == task);
        let stored = usize::from(saved.is_some());
        let preferred = saved.map_or(0, |route| route.model_ids.len());
        let effective_catalog = if task == "chat" {
            effective_chat_catalogue(agent, catalog)
        } else {
            catalog.clone()
        };
        let effective = effective_catalog
            .routes
            .iter()
            .find(|route| route.task == task)
            .or_else(|| {
                (task == "chat")
                    .then(|| catalog.routes.iter().find(|route| route.task == "default"))
                    .flatten()
            });
        let effective_count = if task == "chat" && legacy_mode {
            legacy_selected
        } else {
            effective.map_or(0, |route| route.model_ids.len())
        };
        let status = if preferred > 0 {
            Status::Ok
        } else if !catalog.connections.is_empty() {
            Status::Warning
        } else {
            Status::NotConfigured
        };
        add(
            check,
            status,
            [stored, preferred, effective_count],
            Some(repair),
        );
    }

    let provider_probes = catalog
        .connections
        .iter()
        .enumerate()
        .filter(|(_, connection)| connection.enabled)
        .map(|(index, _)| probes.providers.get(&index).unwrap_or(&Probe::Unchecked))
        .chain(legacy_provider.then_some(&probes.legacy));
    let (checked, reached, failed) = probe_counts(provider_probes);
    add(
        Check::Providers,
        probe_status(checked, reached, failed),
        [checked, reached, failed],
        None,
    );
    let discovered = probes
        .providers
        .values()
        .chain(legacy_provider.then_some(&probes.legacy))
        .filter_map(|probe| match probe {
            Probe::Reached(models) => Some(models.len()),
            _ => None,
        })
        .sum();
    add(
        Check::Discovery,
        if reached > 0 && discovered == 0 {
            Status::Warning
        } else {
            probe_status(checked, reached, failed)
        },
        [reached, discovered, active_models],
        None,
    );

    let mut available = 0;
    let mut absent = 0;
    let mut considered = active_models;
    for model in catalog.models.iter().filter(|model| model.enabled) {
        if let Some(index) = catalog
            .connections
            .iter()
            .position(|connection| connection.id == model.connection_id)
            && let Some(Probe::Reached(names)) = probes.providers.get(&index)
        {
            if names.iter().any(|name| same_model(name, &model.model_id)) {
                available += 1;
            } else {
                absent += 1;
            }
        }
    }
    if legacy_provider && legacy_selected > 0 {
        considered += 1;
        if let Probe::Reached(names) = &probes.legacy {
            if names.iter().any(|name| same_model(name, &agent.model)) {
                available += 1;
            } else {
                absent += 1;
            }
        }
    }
    add(
        Check::Availability,
        probe_status(considered, available, absent),
        [considered, available, absent],
        None,
    );
    add(
        Check::Enabled,
        count_status(catalog.models.len(), active_models < catalog.models.len()),
        [
            active_models,
            catalog.models.len() - active_models,
            catalog
                .connections
                .iter()
                .filter(|connection| !connection.enabled)
                .count(),
        ],
        None,
    );

    let effective = effective_chat_catalogue(agent, catalog);
    let chat_route = effective
        .routes
        .iter()
        .find(|route| route.task == "chat")
        .or_else(|| {
            effective
                .routes
                .iter()
                .find(|route| route.task == "default")
        });
    let chat_models = catalog.models.iter().filter(|model| {
        !legacy_mode
            && model.enabled
            && chat_route.is_some_and(|route| route.model_ids.contains(&model.id))
    });
    let candidates = chat_models.clone().count();
    let text = chat_models
        .clone()
        .filter(|model| model.effective_capabilities().contains(&Capability::Text))
        .count();
    let tools = chat_models
        .filter(|model| {
            model
                .effective_capabilities()
                .contains(&Capability::ToolCalling)
        })
        .count();
    add(
        Check::Capabilities,
        count_status(
            candidates,
            text < candidates || (tools == 0 && !agent.clients.is_empty()),
        ),
        [candidates, text, tools],
        None,
    );

    let known_limits = catalog
        .models
        .iter()
        .filter(|model| model.effective_context_tokens().is_some())
        .count();
    let output_limits = catalog
        .models
        .iter()
        .filter(|model| model.max_output_tokens.is_some())
        .count();
    let tight = catalog
        .models
        .iter()
        .filter(|model| {
            let cap = crate::dispatch::DEFAULT_MAX_OUTPUT_TOKENS;
            let output = model.max_output_tokens.unwrap_or(cap).min(cap);
            model
                .effective_context_tokens()
                .is_some_and(|context| context < output + 40)
        })
        .count();
    let limits_status = if tight > 0 {
        Status::Warning
    } else if known_limits < catalog.models.len() {
        Status::Unknown
    } else {
        count_status(catalog.models.len(), false)
    };
    add(
        Check::Limits,
        limits_status,
        [known_limits, output_limits, tight],
        None,
    );
    add(
        Check::Ledger,
        if ledger.is_some() {
            Status::Ok
        } else {
            Status::Unknown
        },
        [usize::from(ledger.is_some()), 0, 0],
        None,
    );
    let (mut blocked, mut unknown) = (0, 0);
    for quota in &catalog.quotas {
        match ledger.map(|ledger| ledger.remaining(&quota.id, now)) {
            Some(Remaining::Known { tokens: 0, .. }) => blocked += 1,
            Some(Remaining::Known { .. }) => {}
            _ => unknown += 1,
        }
    }
    let quota_status = if unknown > 0 {
        Status::Unknown
    } else {
        count_status(catalog.quotas.len(), blocked > 0)
    };
    add(
        Check::Quotas,
        quota_status,
        [catalog.quotas.len(), blocked, unknown],
        None,
    );

    // "Enabled remote models" counts models whose *derived* locality is remote. It used to count
    // `!model.local`, which made every model the application had discovered — a genuinely local engine
    // included — look remote until the owner found a checkbox. A local engine is not a remote model,
    // and the global permission setting is a separate fact, reported alongside rather than as a verdict
    // on any particular model.
    let mut remote = 0;
    let mut unverified = 0;
    for model in catalog.models.iter().filter(|model| model.enabled) {
        match rc_core::providers::model_locality(catalog, model).locality {
            rc_core::locality::Locality::Remote | rc_core::locality::Locality::LocalNetwork => {
                remote += 1;
            }
            rc_core::locality::Locality::Unknown => unverified += 1,
            rc_core::locality::Locality::OnDevice => {}
        }
    }
    add(
        Check::Remote,
        if remote > 0 && !agent.allow_remote_models {
            Status::Warning
        } else if unverified > 0 {
            Status::Unknown
        } else {
            Status::Ok
        },
        [remote, usize::from(agent.allow_remote_models), unverified],
        None,
    );

    let (peers, reached, failed) = probe_counts(
        (0..agent.clients.len()).map(|index| probes.mcp.get(&index).unwrap_or(&Probe::Unchecked)),
    );
    add(
        Check::McpConnectivity,
        probe_status(peers, reached, failed),
        [peers, reached, failed],
        None,
    );
    let lists = probes
        .mcp
        .values()
        .filter_map(|probe| match probe {
            Probe::Reached(Some(count)) => Some(*count),
            _ => None,
        })
        .collect::<Vec<_>>();
    let live = lists.iter().sum();
    let cached = agent
        .mcp_servers
        .iter()
        .map(|record| record.available().len())
        .sum();
    add(
        Check::McpTools,
        probe_status(peers, lists.len(), 0),
        [lists.len(), live, cached],
        None,
    );
    Diagnosis { findings }
}

fn count_status(total: usize, warning: bool) -> Status {
    if total == 0 {
        Status::NotConfigured
    } else if warning {
        Status::Warning
    } else {
        Status::Ok
    }
}

fn probe_counts<'a, T: 'a>(probes: impl Iterator<Item = &'a Probe<T>>) -> (usize, usize, usize) {
    probes.fold((0, 0, 0), |(total, reached, failed), probe| {
        (
            total + 1,
            reached + usize::from(matches!(probe, Probe::Reached(_))),
            failed + usize::from(matches!(probe, Probe::Failed)),
        )
    })
}

fn probe_status(total: usize, reached: usize, failed: usize) -> Status {
    if total == 0 {
        Status::NotConfigured
    } else if failed > 0 && reached == 0 {
        Status::Error
    } else if failed > 0 {
        Status::Warning
    } else if total > reached {
        Status::Unknown
    } else {
        Status::Ok
    }
}

fn same_model(first: &str, second: &str) -> bool {
    first.strip_suffix(":latest").unwrap_or(first)
        == second.strip_suffix(":latest").unwrap_or(second)
}
