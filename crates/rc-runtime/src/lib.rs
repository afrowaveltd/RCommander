//! `rc-runtime` — the headless execution boundary (Phase 25.5, first slice).
//!
//! Nothing here needs a window system, an event loop or a GUI thread: this is where a request
//! actually meets the owner's budget. The first slice is deliberately one vertical: **model
//! dispatch**, which until now was a contract with no consumer.
//!
//! Why a separate crate: `rc-core` is the platform-independent engine and stays free of network
//! clients, `rc-llm` knows how to talk to a model server and nothing about budgets, and the app
//! crate owns a window. The orchestration that has to happen *between* them — resolve, admit,
//! reserve, persist intent, call, reconcile — belongs in none of those, so it lives here and can
//! be tested with a fake backend and no socket.
//!
//! The rules the dispatcher enforces, in order:
//!
//! 1. a model that cannot be resolved is never dialed ([`rc_core::providers::resolve`]);
//! 2. a request that is not admitted never reaches a backend, and a refusal performs no
//!    reservation and no call ([`rc_core::admission::admit`]);
//! 3. the allowance is reserved **and its dispatch intent persisted** before the call, so a crash
//!    leaves evidence rather than a silently returned allowance;
//! 4. the answer reconciles against reported usage, and unreported usage is charged in full;
//! 5. a provider's rate-limit answer is not usage: the reservation is released and the wait it
//!    announced is recorded, so the next request waits instead of retrying into the wall;
//! 6. if the intent cannot be persisted, the request is not sent at all.

#![recursion_limit = "512"]

pub mod agent_activity;
pub mod agent_browser;
pub mod agent_consultation;
pub mod agent_inbox;
pub mod agent_planning;
pub mod agent_provider;
pub mod agent_provider_tools;
pub mod agent_scheduler;
pub mod agent_waits;
pub mod ai_diagnostics;
pub mod ai_setup;
pub mod analysis_budget;
pub mod analysis_sources;
pub mod answer_continuation;
pub mod billing_view;
pub mod bootstrap;
pub mod bootstrap_agent;
pub mod bootstrap_qualification;
pub mod bootstrap_run;
pub mod broker;
pub mod browser_chrome;
pub mod browser_egress;
pub mod browser_evidence;
pub mod browser_sessions;
pub mod browser_tool;
pub mod capability_routing;
pub mod capability_workshop;
pub mod capacity;
pub mod chat_context;
pub mod configuration;
pub mod context_budget;
pub mod context_regeneration;
pub mod continuation_dispatch;
pub mod dispatch;
pub mod document_analysis;
pub mod document_draft;
pub mod durable_proposals;
pub mod durable_tasks;
pub mod evidence_preview;
pub mod external_sessions;
pub mod file_transfers;
pub mod generation_telemetry;
pub mod household;
pub mod llama_cpp;
pub mod local_service;
pub mod mailbox;
pub mod maintenance;
pub mod memory;
pub mod model_install;
pub mod model_library;
pub mod model_remove;
pub mod model_verification;
pub mod native;
pub mod orders;
pub mod original_analysis;
pub mod preview_sharing;
pub mod project_transfer;
pub mod proposal_recovery;
pub mod provider_diagnostics;
pub mod provider_inspection;
pub mod provider_setup;
pub mod provider_verification;
pub mod provider_view;
pub mod proxy_setup;
pub mod research;
pub mod residence;
pub mod resource_coordination;
pub mod runtime_distribution;
pub mod runtime_store;
pub mod session_store;
pub mod setup_assistant;
pub mod task_continuation;
pub mod task_continuation_flow;
pub mod task_events;
pub mod task_wait_service;
pub mod task_wait_tools;
pub mod toolkits;
pub mod verification_admission;
pub mod workload_approval;
pub mod workload_board;
pub mod workload_exec;
pub mod workload_planner;
pub mod workload_proposal;
pub mod workload_rescue;
pub mod workload_run;
pub mod workplace_tasks;
pub mod workplace_view;
pub mod workspace_edits;
pub mod workspace_synthesis;

pub use broker::{
    AuditSink, ToolBroker, ToolCallRequest, ToolOutcome, ToolReceipt, ToolTransport,
    operations_for, profile_offers,
};
pub use dispatch::{Backend, DispatchOutcome, DispatchRequest, Dispatcher, LlmBackend, Receipt};
pub use research::{RESEARCH_SERVER, ResearchTransport};

pub mod visual;
pub mod visual_provider;
