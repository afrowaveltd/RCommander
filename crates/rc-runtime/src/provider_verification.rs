//! Opt-in active provider verification types (Milestone 2A).
//!
//! Passive inspection lives in [`crate::provider_inspection`]. Active checks are always explicit:
//! metadata-only checks never generate tokens, and any inference check must be enabled by the
//! caller with a bounded output allowance. Nothing in this module runs automatically.

use rc_core::provider_evidence::EvidenceEnvironment;
use serde::{Deserialize, Serialize};

/// Hard ceiling for an active verification generation, even when a caller asks for more.
pub const MAX_VERIFICATION_OUTPUT_TOKENS: u32 = 64;
/// Upper bound for a metadata verification request, independent of connection settings.
pub const MAX_VERIFICATION_METADATA_TIMEOUT_SECONDS: u64 = 10;
/// Upper bound for the single bounded verification generation request.
pub const MAX_VERIFICATION_GENERATION_TIMEOUT_SECONDS: u64 = 30;

/// What an explicitly requested verification is allowed to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerificationScope {
    /// Ask the endpoint for its model listing (`GET /models`). Metadata only; no inference.
    pub metadata: bool,
    /// Send one bounded plain chat request. Potentially chargeable for a remote provider.
    pub generation: bool,
    /// Prefer streaming for the generation check. When `false`, a non-streaming request is used.
    pub streaming: bool,
    /// Requested output cap; clamped to `1..=MAX_VERIFICATION_OUTPUT_TOKENS`.
    pub max_output_tokens: u32,
    /// Whether the caller is verifying a real installed endpoint or a deterministic fixture.
    pub environment: EvidenceEnvironment,
}

impl VerificationScope {
    /// Safe default: metadata only, no generation, fixture-marked until a caller says otherwise.
    pub fn metadata_only() -> Self {
        Self {
            metadata: true,
            generation: false,
            streaming: false,
            max_output_tokens: 16,
            environment: EvidenceEnvironment::Live,
        }
    }

    /// Explicit bounded generation check (one request, capped output).
    pub fn bounded_generation(streaming: bool) -> Self {
        Self {
            metadata: true,
            generation: true,
            streaming,
            max_output_tokens: 16,
            environment: EvidenceEnvironment::Live,
        }
    }

    pub fn with_environment(mut self, environment: EvidenceEnvironment) -> Self {
        self.environment = environment;
        self
    }

    pub fn output_limit(&self) -> u32 {
        self.max_output_tokens
            .clamp(1, MAX_VERIFICATION_OUTPUT_TOKENS)
    }
}

/// One completed verification step.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerificationStep {
    /// Machine-readable step name (`metadata_listing`, `inference`, `usage`, ...).
    pub step: String,
    pub ok: bool,
    /// Bounded, sanitized explanation; never contains credentials or generated prompt content.
    pub detail: String,
}

/// Result of an explicit verification run.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerificationReport {
    pub connection_id: String,
    pub model_id: Option<String>,
    pub scope: VerificationScope,
    pub steps: Vec<VerificationStep>,
    pub evidence_recorded: usize,
    /// True when no inference request was sent.
    pub metadata_only: bool,
}

impl VerificationReport {
    pub fn step(&self, step: &str) -> Option<&VerificationStep> {
        self.steps.iter().find(|entry| entry.step == step)
    }
}
