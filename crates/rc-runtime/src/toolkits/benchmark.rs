//! Reproducible toolkit recommendation benchmark harness.
//!
//! The deterministic baseline is always available and needs no inference provider. Optional
//! model adapters are represented by `RecommendationModelAdapter`; they are never downloaded or
//! started automatically and an unavailable adapter is reported honestly instead of being
//! replaced with fabricated measurements.

use super::*;
use crate::durable_tasks::SqliteTaskStore;
use rc_core::capabilities::{CapabilityRecord, Locality, Readiness};
use rc_core::mcptools::{Danger, ToolTrust};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::time::Instant;

/// Catalogue sizes used for synthetic scale measurements in addition to the real catalogue.
pub const SYNTHETIC_CATALOGUE_SIZES: [usize; 2] = [100, 1_000];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BenchmarkCaseKind {
    ExactTool,
    NaturalLanguage,
    MultipleCapabilities,
    Ambiguous,
    Negation,
    NoAction,
    Unavailable,
    SimilarNames,
    ConditionalAvailability,
}

/// One held-out evaluation intent. These intents are fixed before measurement and are not used to
/// adjust ranking weights.
#[derive(Clone, Debug)]
pub struct BenchmarkCase {
    pub id: &'static str,
    pub text: &'static str,
    pub kind: BenchmarkCaseKind,
    pub expected_tool: Option<&'static str>,
    pub expected_any_families: &'static [&'static str],
    pub excluded_families: &'static [&'static str],
}

impl BenchmarkCase {
    fn expects_abstention(&self) -> bool {
        matches!(
            self.kind,
            BenchmarkCaseKind::NoAction
                | BenchmarkCaseKind::Ambiguous
                | BenchmarkCaseKind::Unavailable
                | BenchmarkCaseKind::ConditionalAvailability
        )
    }
}

/// Fresh held-out evaluation intents covering exact requests, NL descriptions, multi-capability,
/// ambiguity, negation, no-action, unavailable tools, similar names and conditional availability.
pub fn default_heldout_cases() -> Vec<BenchmarkCase> {
    vec![
        BenchmarkCase {
            id: "exact_git_status",
            text: "file_manager_mcp__git_status",
            kind: BenchmarkCaseKind::ExactTool,
            expected_tool: Some("file_manager_mcp__git_status"),
            expected_any_families: &["git"],
            excluded_families: &[],
        },
        BenchmarkCase {
            id: "exact_read_text",
            text: "file_manager_mcp__read_text_file",
            kind: BenchmarkCaseKind::ExactTool,
            expected_tool: Some("file_manager_mcp__read_text_file"),
            expected_any_families: &["filesystem", "document"],
            excluded_families: &[],
        },
        BenchmarkCase {
            id: "nl_git_history",
            text: "I want to inspect the commit history and branches of this repository.",
            kind: BenchmarkCaseKind::NaturalLanguage,
            expected_tool: None,
            expected_any_families: &["git"],
            excluded_families: &[],
        },
        BenchmarkCase {
            id: "nl_rust_compile",
            text: "Please compile and test my Rust project.",
            kind: BenchmarkCaseKind::NaturalLanguage,
            expected_tool: None,
            expected_any_families: &["rust_development"],
            excluded_families: &[],
        },
        BenchmarkCase {
            id: "multi_files_git",
            text: "I need filesystem and Git tools.",
            kind: BenchmarkCaseKind::MultipleCapabilities,
            expected_tool: None,
            expected_any_families: &["filesystem", "git"],
            excluded_families: &[],
        },
        BenchmarkCase {
            id: "multi_doc_translate",
            text: "I need document and translation tools.",
            kind: BenchmarkCaseKind::MultipleCapabilities,
            expected_tool: None,
            expected_any_families: &["document"],
            excluded_families: &[],
        },
        BenchmarkCase {
            id: "ambiguous_generic",
            text: "Please prepare the tools I need for this work.",
            kind: BenchmarkCaseKind::Ambiguous,
            expected_tool: None,
            expected_any_families: &[],
            excluded_families: &[],
        },
        BenchmarkCase {
            id: "negation_filesystem_no_network",
            text: "I need filesystem tools, but no network tools.",
            kind: BenchmarkCaseKind::Negation,
            expected_tool: None,
            expected_any_families: &["filesystem"],
            excluded_families: &["network"],
        },
        BenchmarkCase {
            id: "no_action_postgres",
            text: "I am only discussing PostgreSQL. Do not prepare anything.",
            kind: BenchmarkCaseKind::NoAction,
            expected_tool: None,
            expected_any_families: &[],
            excluded_families: &["database"],
        },
        BenchmarkCase {
            id: "unavailable_translation",
            text: "Please prepare translation tools.",
            kind: BenchmarkCaseKind::Unavailable,
            expected_tool: None,
            expected_any_families: &["translation"],
            excluded_families: &[],
        },
        BenchmarkCase {
            id: "similar_git_status",
            text: "Show me the Git status of the repository.",
            kind: BenchmarkCaseKind::SimilarNames,
            expected_tool: Some("file_manager_mcp__git_status"),
            expected_any_families: &["git"],
            excluded_families: &[],
        },
        BenchmarkCase {
            id: "similar_git_log",
            text: "Show me recent Git commits with git_log.",
            kind: BenchmarkCaseKind::SimilarNames,
            expected_tool: Some("file_manager_mcp__git_log"),
            expected_any_families: &["git"],
            excluded_families: &[],
        },
        BenchmarkCase {
            id: "conditional_orders",
            text: "I need order participation tools.",
            kind: BenchmarkCaseKind::ConditionalAvailability,
            expected_tool: None,
            expected_any_families: &["orders"],
            excluded_families: &[],
        },
    ]
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BenchmarkCaseResult {
    pub id: String,
    pub kind: BenchmarkCaseKind,
    pub latency_micros: u64,
    pub recommended: Vec<String>,
    pub top1: bool,
    pub top3: bool,
    pub top5: bool,
    pub correct_abstention: bool,
    pub incorrect_recommendation: bool,
    pub missed_capability: bool,
    pub needs_clarification: bool,
    pub no_action: bool,
    pub compact_toolkit_bytes: usize,
    pub estimated_tokens: u64,
    pub inference_calls: u32,
    pub retries: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ContextComparison {
    pub full_catalogue_injection_bytes: usize,
    pub full_catalogue_estimated_tokens: u64,
    pub compact_discovery_bytes: usize,
    pub compact_discovery_estimated_tokens: u64,
    pub activity_toolkit_view_bytes: usize,
    pub activity_toolkit_estimated_tokens: u64,
    pub provider_context_bytes: usize,
    pub provider_context_estimated_tokens: u64,
    pub recommendation_view_bytes: usize,
    pub recommendation_view_estimated_tokens: u64,
    pub token_method: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ModelAdapterStatus {
    pub name: String,
    pub available: bool,
    pub measured: bool,
    pub reason: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BenchmarkReport {
    pub strategy: String,
    pub catalogue_label: String,
    pub catalogue_entries: usize,
    pub catalogue_serialized_bytes: usize,
    pub catalogue_shallow_struct_bytes: usize,
    pub cases: usize,
    pub expected_answer_cases: usize,
    pub abstention_cases: usize,
    pub top1_rate: f64,
    pub top3_rate: f64,
    pub top5_rate: f64,
    pub correct_abstention_rate: f64,
    pub incorrect_recommendations: u64,
    pub missed_capabilities: u64,
    pub clarification_requests: u64,
    pub mean_latency_micros: f64,
    pub p50_latency_micros: u64,
    pub p95_latency_micros: u64,
    pub total_inference_calls: u64,
    pub model_retries: u64,
    pub cache_reusable: bool,
    pub activity_switch_isolated: bool,
    pub parallel_orders_isolated: bool,
    pub context: ContextComparison,
    pub model_adapters: Vec<ModelAdapterStatus>,
    pub results: Vec<BenchmarkCaseResult>,
}

/// Optional, replaceable model adapter. Implementations must not be started or downloaded by the
/// benchmark automatically.
pub trait RecommendationModelAdapter {
    fn name(&self) -> &str;
    fn available(&self) -> bool;
    fn unavailable_reason(&self) -> String {
        "adapter is not configured in this environment".to_string()
    }
    fn rank(
        &self,
        _catalogue: &ToolkitCatalogue,
        _text: &str,
        _max_batch: usize,
    ) -> Result<Vec<BenchmarkRecommendation>, String> {
        Err(self.unavailable_reason())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BenchmarkRecommendation {
    pub tool_id: String,
    pub reason: String,
}

/// Built-in status entry for Laya/Tev1-style local adapters: no model is downloaded or launched,
/// and without an explicitly configured adapter the measurements are reported unavailable.
pub fn model_adapter_statuses(
    adapters: &[&dyn RecommendationModelAdapter],
) -> Vec<ModelAdapterStatus> {
    let mut statuses = Vec::new();
    for name in ["laya", "tev1"] {
        let configured = adapters.iter().find(|adapter| adapter.name() == name);
        statuses.push(match configured {
            Some(adapter) if adapter.available() => ModelAdapterStatus {
                name: name.to_string(),
                available: true,
                measured: false,
                reason: "adapter registered; model measurements are produced by its dedicated benchmark run".to_string(),
            },
            Some(adapter) => ModelAdapterStatus {
                name: name.to_string(),
                available: false,
                measured: false,
                reason: adapter.unavailable_reason(),
            },
            None => ModelAdapterStatus {
                name: name.to_string(),
                available: false,
                measured: false,
                reason: "no adapter configured; automatic download or provider launch is intentionally disabled".to_string(),
            },
        });
    }
    for adapter in adapters {
        if !statuses.iter().any(|row| row.name == adapter.name()) {
            statuses.push(ModelAdapterStatus {
                name: adapter.name().to_string(),
                available: adapter.available(),
                measured: false,
                reason: if adapter.available() {
                    "adapter registered; hybrid model measurement is optional and not part of deterministic baseline".to_string()
                } else {
                    adapter.unavailable_reason()
                },
            });
        }
    }
    statuses
}

/// Build a reproducible synthetic catalogue of `target_size` capabilities by extending `base`
/// with deterministic entries whose names, summaries, families and schemas are realistic enough
/// to exercise ranking, schema-byte accounting and context-size comparisons.
pub fn synthetic_catalogue(base: &ToolkitCatalogue, target_size: usize) -> ToolkitCatalogue {
    let mut entries = base.entries().to_vec();
    let families = [
        FAMILY_FILESYSTEM,
        FAMILY_GIT,
        FAMILY_DOCUMENT,
        FAMILY_RUST_DEVELOPMENT,
        FAMILY_NETWORK,
        FAMILY_DEVELOPMENT,
    ];
    let verbs = [
        "inspect",
        "summarize",
        "validate",
        "export",
        "search",
        "compare",
        "render",
        "verify",
    ];
    while entries.len() < target_size {
        let index = entries.len();
        let family = families[index % families.len()];
        let verb = verbs[index % verbs.len()];
        let tool = format!("benchmark_{verb}_{index:05}");
        let schema = format!(
            r#"{{"type":"object","properties":{{"target":{{"type":"string","description":"{family} target for {tool}"}},"limit":{{"type":"integer","minimum":1}}}},"required":["target"],"additionalProperties":false}}"#
        );
        let summary = format!(
            "Synthetic benchmark capability {index}: {verb} a {family} resource with deterministic validation and bounded output."
        );
        entries.push(
            ToolkitEntry::from_record(
                CapabilityRecord {
                    server: "synthetic_benchmark".to_string(),
                    tool: tool.clone(),
                    summary,
                    keywords: vec![
                        verb.to_string(),
                        family.replace('_', " "),
                        "benchmark".to_string(),
                    ],
                    categories: vec![family.to_string()],
                    danger: Danger::ReadOnly,
                    trust: ToolTrust::Allow,
                    locality: Locality::Local,
                    readiness: Readiness::Ready,
                    readiness_reason: String::new(),
                    revision: rc_core::transaction::hash_bytes(schema.as_bytes()),
                    configuration: None,
                    schema: Some(schema),
                },
                ToolkitSource::PluginMcp,
            )
            .with_families(&[family]),
        );
    }
    ToolkitCatalogue::new(entries)
}

fn serialized_catalogue_bytes(catalogue: &ToolkitCatalogue) -> usize {
    let material: Vec<serde_json::Value> = catalogue
        .entries()
        .iter()
        .map(|entry| {
            serde_json::json!({
                "id": entry.id(),
                "summary": entry.record.summary,
                "schema": entry.record.schema,
            })
        })
        .collect();
    serde_json::to_vec(&material)
        .map(|bytes| bytes.len())
        .unwrap_or(0)
}

/// Run the deterministic baseline on the given catalogue through the real `ToolkitService`.
/// Every call uses a fresh authenticated owner context so results are independent; SQLite state
/// persists in the store only as recommendation/feedback records.
pub fn benchmark_deterministic(
    store: &SqliteTaskStore,
    catalogue: &ToolkitCatalogue,
    label: &str,
    cases: &[BenchmarkCase],
    now: i64,
) -> BenchmarkReport {
    let service = ToolkitService::new(store.clone(), catalogue.clone());
    let profile_id = format!("benchmark-{label}");
    let mut results = Vec::new();
    let mut top1_hits = 0usize;
    let mut top3_hits = 0usize;
    let mut top5_hits = 0usize;
    let mut expected_answer_cases = 0usize;
    let mut abstention_cases = 0usize;
    let mut correct_abstentions = 0usize;
    let mut incorrect_recommendations = 0u64;
    let mut missed_capabilities = 0u64;
    let mut clarifications = 0u64;
    let mut provider_context_bytes = 0usize;
    let mut provider_context_tokens = 0u64;
    let mut toolkit_view_bytes = 0usize;
    let mut toolkit_view_tokens = 0u64;
    let mut recommendation_view_bytes = 0usize;
    let mut recommendation_view_tokens = 0u64;
    for (index, case) in cases.iter().enumerate() {
        let scope = ToolkitScope::new(profile_id.clone(), format!("bench-{label}-{index}"));
        let context = if case.kind == BenchmarkCaseKind::ConditionalAvailability {
            ToolkitContext::new(scope, "eval").with_granted_permissions(Some(BTreeSet::new()))
        } else {
            ToolkitContext::new(scope, "eval")
        };
        let started = Instant::now();
        let mut request = if case.kind == BenchmarkCaseKind::NoAction {
            ToolkitTaskRequest {
                operation: Some(ToolkitTaskOperation::Prepare),
                request_text: Some(case.text.to_string()),
                ..ToolkitTaskRequest::default()
            }
        } else if matches!(
            case.kind,
            BenchmarkCaseKind::ExactTool
                | BenchmarkCaseKind::Ambiguous
                | BenchmarkCaseKind::Unavailable
                | BenchmarkCaseKind::ConditionalAvailability
        ) {
            ToolkitTaskRequest {
                operation: Some(ToolkitTaskOperation::Prepare),
                request_text: Some(case.text.to_string()),
                tools: case
                    .expected_tool
                    .map(|tool| vec![tool.to_string()])
                    .unwrap_or_default(),
                ..ToolkitTaskRequest::default()
            }
        } else {
            ToolkitTaskRequest {
                operation: Some(ToolkitTaskOperation::Recommend),
                request_text: Some(case.text.to_string()),
                max_batch: Some(4),
                ..ToolkitTaskRequest::default()
            }
        };
        if case.kind == BenchmarkCaseKind::ExactTool {
            request.operation = Some(ToolkitTaskOperation::Describe);
            request.tool_id = case.expected_tool.map(str::to_string);
        }
        let outcome = service.execute(&context, &request, now + index as i64);
        let latency_micros = started.elapsed().as_micros() as u64;
        let mut recommended = Vec::new();
        let mut needs_clarification = false;
        let mut no_action = false;
        let mut compact_toolkit_bytes = 0usize;
        let mut estimated_tokens = 0u64;
        let mut missing_for_case = false;
        match outcome {
            Ok(result) => {
                needs_clarification = result.needs_clarification;
                no_action = result.no_action;
                if case.kind == BenchmarkCaseKind::ExactTool {
                    if let Some(description) = &result.description {
                        recommended.push(description.id.clone());
                    }
                } else if let Some(view) = &result.toolkit {
                    compact_toolkit_bytes = view.context.compact_view_bytes;
                    estimated_tokens = view.context.toolkit_estimated_tokens;
                    if !view.effective_tools.is_empty() {
                        toolkit_view_bytes = view.context.compact_view_bytes;
                        toolkit_view_tokens = view.context.toolkit_estimated_tokens;
                        let rendered = service
                            .render_provider_context(view, &ToolkitContextOptions::default());
                        provider_context_bytes = rendered.measured_bytes;
                        provider_context_tokens = rendered.estimated_tokens;
                    }
                    if let Some(rec) = &result.recommendation {
                        recommended = rec.tools.iter().map(|tool| tool.tool_id.clone()).collect();
                        let rec_bytes = serde_json::to_vec(rec)
                            .map(|bytes| bytes.len())
                            .unwrap_or(0);
                        recommendation_view_bytes = rec_bytes;
                        recommendation_view_tokens = crate::context_budget::estimate_text_tokens(
                            &serde_json::to_string(rec).unwrap_or_default(),
                        );
                    }
                }
                if let Some(rec) = &result.recommendation {
                    recommended = rec.tools.iter().map(|tool| tool.tool_id.clone()).collect();
                    let rec_bytes = serde_json::to_vec(rec)
                        .map(|bytes| bytes.len())
                        .unwrap_or(0);
                    recommendation_view_bytes = rec_bytes;
                    recommendation_view_tokens = crate::context_budget::estimate_text_tokens(
                        &serde_json::to_string(rec).unwrap_or_default(),
                    );
                }
                missing_for_case = !result.missing.is_empty() || !result.unauthorized.is_empty();
                if needs_clarification {
                    clarifications += 1;
                }
            }
            Err(_) => {
                // Deterministic validation errors count as abstention/no change, never as a hit.
            }
        }
        let top_index = if case.kind == BenchmarkCaseKind::ExactTool {
            recommended
                .iter()
                .position(|tool| Some(tool.as_str()) == case.expected_tool)
        } else if case.expects_abstention() {
            None
        } else if let Some(expected_tool) = case.expected_tool {
            recommended
                .iter()
                .position(|tool| tool == expected_tool)
                .or_else(|| {
                    recommended.iter().position(|tool| {
                        catalogue.entry_by_id(tool).is_some_and(|entry| {
                            entry
                                .families
                                .iter()
                                .any(|family| case.expected_any_families.contains(&family.as_str()))
                        })
                    })
                })
        } else {
            recommended.iter().position(|tool| {
                catalogue.entry_by_id(tool).is_some_and(|entry| {
                    entry
                        .families
                        .iter()
                        .any(|family| case.expected_any_families.contains(&family.as_str()))
                })
            })
        };
        let mut top1 = false;
        let mut top3 = false;
        let mut top5 = false;
        let mut correct_abstention = false;
        if !case.expects_abstention() {
            expected_answer_cases += 1;
            top1 = top_index == Some(0);
            top3 = top_index.is_some_and(|position| position < 3);
            top5 = top_index.is_some_and(|position| position < 5);
            top1_hits += usize::from(top1);
            top3_hits += usize::from(top3);
            top5_hits += usize::from(top5);
            if top_index.is_none() {
                missed_capabilities += 1;
            }
        } else {
            abstention_cases += 1;
            correct_abstention = match case.kind {
                BenchmarkCaseKind::NoAction => no_action && recommended.is_empty(),
                BenchmarkCaseKind::Ambiguous => needs_clarification && recommended.is_empty(),
                BenchmarkCaseKind::Unavailable => missing_for_case && recommended.is_empty(),
                BenchmarkCaseKind::ConditionalAvailability => {
                    missing_for_case && recommended.is_empty()
                }
                _ => false,
            };
            if correct_abstention {
                correct_abstentions += 1;
            }
            if !recommended.is_empty() {
                incorrect_recommendations += 1;
            }
        }
        let excluded_hit = recommended.iter().any(|tool| {
            catalogue.entry_by_id(tool).is_some_and(|entry| {
                entry
                    .families
                    .iter()
                    .any(|family| case.excluded_families.contains(&family.as_str()))
            })
        });
        if excluded_hit {
            incorrect_recommendations += 1;
        }
        if !case.expects_abstention() && recommended.is_empty() {
            incorrect_recommendations += 0;
        }
        results.push(BenchmarkCaseResult {
            id: case.id.to_string(),
            kind: case.kind,
            latency_micros,
            recommended,
            top1,
            top3,
            top5,
            correct_abstention,
            incorrect_recommendation: excluded_hit,
            missed_capability: !case.expects_abstention() && top_index.is_none(),
            needs_clarification,
            no_action,
            compact_toolkit_bytes,
            estimated_tokens,
            inference_calls: 0,
            retries: 0,
        });
    }
    // Activity-switch and parallel-order isolation checks using the real service.
    let scope = ToolkitScope::new(profile_id.clone(), "bench-signals");
    let main_scope = scope.clone().with_order(Some("ord:a".into()), Some(1));
    let ctx_main = ToolkitContext::new(main_scope.clone(), "dev");
    let ctx_main_current = ToolkitContext::current(main_scope);
    let ctx_other_order = ToolkitContext::new(
        scope.clone().with_order(Some("ord:b".into()), Some(1)),
        "dev",
    );
    let mut add_dev = ToolkitTaskRequest {
        operation: Some(ToolkitTaskOperation::Add),
        tools: vec!["file_manager_mcp__list_directory".into()],
        ..ToolkitTaskRequest::default()
    };
    let _ = service.execute(&ctx_main, &add_dev, now + 100);
    add_dev.tools = vec!["file_manager_mcp__git_status".into()];
    let _ = service.execute(&ctx_other_order, &add_dev, now + 101);
    let mut switch = ToolkitTaskRequest {
        operation: Some(ToolkitTaskOperation::SwitchActivity),
        activity_id: Some("docs".into()),
        activity_revision: Some(1),
        ..ToolkitTaskRequest::default()
    };
    let switched = service
        .execute(&ctx_main_current, &switch, now + 102)
        .is_ok();
    switch.activity_revision = Some(2);
    let _ = service.execute(&ctx_main_current, &switch, now + 103);
    let (activity_switch_isolated, parallel_orders_isolated) = match (
        service.execute(
            &ctx_main_current,
            &ToolkitTaskRequest {
                operation: Some(ToolkitTaskOperation::Inspect),
                ..ToolkitTaskRequest::default()
            },
            now + 104,
        ),
        service.execute(
            &ctx_other_order,
            &ToolkitTaskRequest {
                operation: Some(ToolkitTaskOperation::Inspect),
                ..ToolkitTaskRequest::default()
            },
            now + 104,
        ),
    ) {
        (Ok(first), Ok(second)) => (
            switched
                && first.toolkit.as_ref().is_some_and(|view| {
                    view.activity_id == "docs" && view.available_tools.is_empty()
                }),
            second.toolkit.as_ref().is_some_and(|view| {
                view.available_tools == vec!["file_manager_mcp__git_status".to_string()]
            }),
        ),
        _ => (false, false),
    };
    // Cache reuse check: same toolkit view renders to identical fingerprint/bytes.
    let cache_context = ToolkitContext::new(scope.clone(), "cache");
    let mut cache_prepare = ToolkitTaskRequest {
        operation: Some(ToolkitTaskOperation::Prepare),
        request_text: Some("Please prepare filesystem tools.".into()),
        ..ToolkitTaskRequest::default()
    };
    let cache_reusable;
    if let Ok(prepared) = service.execute(&cache_context, &cache_prepare, now + 105)
        && let Some(view) = prepared.toolkit.as_ref()
    {
        let first = service.render_provider_context(view, &ToolkitContextOptions::default());
        let second = service.render_provider_context(view, &ToolkitContextOptions::default());
        cache_reusable = first.context_fingerprint == second.context_fingerprint
            && first.measured_bytes == second.measured_bytes;
        toolkit_view_bytes = view.context.compact_view_bytes;
        toolkit_view_tokens = view.context.toolkit_estimated_tokens;
        provider_context_bytes = first.measured_bytes;
        provider_context_tokens = first.estimated_tokens;
    } else {
        cache_reusable = false;
    }
    let _ = &mut cache_prepare;
    let full_bytes = serialized_catalogue_bytes(catalogue);
    let full_tokens = crate::context_budget::estimate_text_tokens(&"x".repeat(full_bytes));
    let mut latencies: Vec<u64> = results.iter().map(|row| row.latency_micros).collect();
    latencies.sort_unstable();
    let p50 = latencies
        .get(latencies.len().saturating_sub(1) / 2)
        .copied()
        .unwrap_or(0);
    let p95_index = ((latencies.len() as f64 * 0.95).ceil() as usize).saturating_sub(1);
    let p95 = latencies
        .get(p95_index.min(latencies.len().saturating_sub(1)))
        .copied()
        .unwrap_or(0);
    let mean = if latencies.is_empty() {
        0.0
    } else {
        latencies.iter().map(|value| *value as f64).sum::<f64>() / latencies.len() as f64
    };
    // Compact discovery response bytes: one bounded catalogue search returning at most 5 entries.
    let discovery_bytes = rc_core::capabilities::CapabilityIndex::build(
        catalogue
            .entries()
            .iter()
            .map(|entry| entry.record.clone())
            .collect(),
    )
    .search(&rc_core::capabilities::CapabilityQuery::new("git status"))
    .ok()
    .and_then(|page| serde_json::to_vec(&page).ok())
    .map(|bytes| bytes.len())
    .unwrap_or(0);
    BenchmarkReport {
        strategy: "deterministic_catalogue_lookup".to_string(),
        catalogue_label: label.to_string(),
        catalogue_entries: catalogue.len(),
        catalogue_serialized_bytes: full_bytes,
        catalogue_shallow_struct_bytes: catalogue
            .entries()
            .iter()
            .map(|entry| std::mem::size_of::<ToolkitEntry>() + entry.record.tool.len() + entry.record.summary.len())
            .sum(),
        cases: cases.len(),
        expected_answer_cases,
        abstention_cases,
        top1_rate: ratio(top1_hits, expected_answer_cases),
        top3_rate: ratio(top3_hits, expected_answer_cases),
        top5_rate: ratio(top5_hits, expected_answer_cases),
        correct_abstention_rate: ratio(correct_abstentions, abstention_cases),
        incorrect_recommendations,
        missed_capabilities,
        clarification_requests: clarifications,
        mean_latency_micros: mean,
        p50_latency_micros: p50,
        p95_latency_micros: p95,
        total_inference_calls: 0,
        model_retries: 0,
        cache_reusable,
        activity_switch_isolated,
        parallel_orders_isolated,
        context: ContextComparison {
            full_catalogue_injection_bytes: full_bytes,
            full_catalogue_estimated_tokens: full_tokens,
            compact_discovery_bytes: discovery_bytes,
            compact_discovery_estimated_tokens: crate::context_budget::estimate_text_tokens(
                &"x".repeat(discovery_bytes),
            ),
            activity_toolkit_view_bytes: toolkit_view_bytes,
            activity_toolkit_estimated_tokens: toolkit_view_tokens,
            provider_context_bytes,
            provider_context_estimated_tokens: provider_context_tokens,
            recommendation_view_bytes,
            recommendation_view_estimated_tokens: recommendation_view_tokens,
            token_method: "estimated with rc_runtime::context_budget::estimate_text_tokens over measured JSON bytes; bytes are measured".to_string(),
        },
        model_adapters: model_adapter_statuses(&[]),
        results,
    }
}

fn ratio(numerator: usize, denominator: usize) -> f64 {
    if denominator == 0 {
        0.0
    } else {
        numerator as f64 / denominator as f64
    }
}

/// Run the deterministic baseline against the actual catalogue and synthetic 100/1,000-entry
/// catalogues. Model adapters are only listed; no model is downloaded or launched.
pub fn benchmark_deterministic_suite(
    store: &SqliteTaskStore,
    base_catalogue: &ToolkitCatalogue,
    label: &str,
    cases: &[BenchmarkCase],
    now: i64,
) -> Vec<BenchmarkReport> {
    let mut reports = vec![benchmark_deterministic(
        store,
        base_catalogue,
        label,
        cases,
        now,
    )];
    for size in SYNTHETIC_CATALOGUE_SIZES {
        if base_catalogue.len() >= size {
            continue;
        }
        let synthetic = synthetic_catalogue(base_catalogue, size);
        reports.push(benchmark_deterministic(
            store,
            &synthetic,
            &format!("{label}_synthetic_{size}"),
            cases,
            now + 10_000,
        ));
    }
    reports
}
