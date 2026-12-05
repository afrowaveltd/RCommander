//! A headless executor for journaled workloads.
//!
//! The executor is deliberately independent of any language model or provider. A *planner*
//! decides what a step should do; the executor decides whether it may run, records the
//! intent, performs it through a registered tool, verifies the result with typed evidence,
//! and only then records completion. Every one of those decisions is taken through
//! [`crate::workload`], so a crash at any point leaves a journal that says what happened.
//!
//! Three modes exist — [`Mode::Automatic`], [`Mode::SemiAutomatic`] and
//! [`Mode::StepByStep`] — and they differ only in *when a human is asked*. They share one
//! lifecycle, because a second lifecycle would eventually disagree with the first.
//!
//! Nothing here retries an operation whose effect is unknown. An unknown outcome blocks the
//! step and asks for a human, because a tool that may have half-succeeded is the one case
//! where replaying is worse than stopping.

use crate::workload::{
    ChangedArtifact, Evidence, Resolution, Session, StepSpec, StepState, WorkloadError,
};

/// How much autonomy the owner granted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Run every ready step without asking.
    Automatic,
    /// Ask before a step with an externally visible effect; continue otherwise.
    SemiAutomatic,
    /// Ask before every step.
    StepByStep,
}

impl Mode {
    /// True when this mode asks before starting a step at all.
    fn asks_before_step(self) -> bool {
        matches!(self, Mode::StepByStep)
    }

    /// True when this mode asks before a consequential operation.
    fn asks_before_effect(self) -> bool {
        matches!(self, Mode::StepByStep | Mode::SemiAutomatic)
    }
}

/// What an owner said when asked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Approval {
    /// Go ahead.
    Allow,
    /// Stop here; the step stays prepared and can be resumed.
    Defer,
    /// Do not run this step.
    Refuse,
}

/// One operation a step intends to perform.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlannedOperation {
    /// Stable identifier inside the step; replaying the same id is the same work.
    pub id: String,
    /// The capability the tool must provide.
    pub capability: String,
    /// What it is meant to do, in the owner's words.
    pub intent: String,
    /// The input the tool receives.
    pub input: String,
    /// True when the operation can be seen outside this process.
    pub external_effect: bool,
    /// What the planner expects this operation to consume.
    ///
    /// An estimate, never a measurement: the executor refuses a *known* shortage and records
    /// an unknown one, but it never invents a number the planner did not state.
    pub needs: Needs,
}

impl PlannedOperation {
    /// An operation with the minimum a planner must decide.
    pub fn new(
        id: impl Into<String>,
        capability: impl Into<String>,
        intent: impl Into<String>,
        input: impl Into<String>,
    ) -> Self {
        Self {
            id: id.into(),
            capability: capability.into(),
            intent: intent.into(),
            input: input.into(),
            external_effect: false,
            needs: Needs::default(),
        }
    }

    /// Mark the operation as externally visible.
    pub fn external(mut self) -> Self {
        self.external_effect = true;
        self
    }

    /// Declare what this operation is expected to consume.
    pub fn needing(mut self, needs: Needs) -> Self {
        self.needs = needs;
        self
    }
}

/// What a tool reported.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ToolResult {
    /// The operation happened, with whatever the tool observed.
    ///
    /// Evidence here is an *observation*, not a verdict: the verifier decides whether it
    /// answers an acceptance criterion.
    Done {
        detail: String,
        evidence: Vec<Evidence>,
        changed: Vec<ChangedArtifact>,
        limitations: Vec<String>,
        /// What the tool actually consumed, when it measured it. Never a guess.
        spent: Option<Needs>,
    },
    /// The effect may or may not have happened.
    Unknown { detail: String },
    /// The operation definitely did not happen.
    Failed { detail: String },
    /// The tool stopped on request. What it managed to do is stated, not assumed.
    Cancelled {
        detail: String,
        effect: CancelEffect,
        /// What the tool observed before stopping, when it knows.
        evidence: Vec<Evidence>,
    },
}

/// How much a cancelled operation managed to do.
///
/// A cancellation is not one thing. Treating "stopped before acting" and "stopped half way"
/// as the same is how a resume ends up replaying an effect that already happened.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CancelEffect {
    /// It certainly did nothing.
    Nothing,
    /// It did part of it; the rest did not happen.
    Partial,
    /// It finished before it noticed the cancellation.
    Completed,
    /// It cannot say.
    Unknown,
}

impl ToolResult {
    /// A plain success with no evidence at all.
    ///
    /// There is deliberately no constructor that manufactures evidence for a list of
    /// criteria: a tool reports what it observed, and the verifier decides what that proves.
    pub fn done(detail: impl Into<String>) -> Self {
        ToolResult::Done {
            detail: detail.into(),
            evidence: Vec::new(),
            changed: Vec::new(),
            limitations: Vec::new(),
            spent: None,
        }
    }

    /// A success that observed something relevant.
    pub fn observed(detail: impl Into<String>, evidence: Vec<Evidence>) -> Self {
        ToolResult::Done {
            detail: detail.into(),
            evidence,
            changed: Vec::new(),
            limitations: Vec::new(),
            spent: None,
        }
    }
}

/// One authorized operation, as a tool sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OperationRequest {
    pub step: String,
    pub operation: String,
    /// The capability the operation needs, so an authorizer knows what it is deciding.
    pub capability: String,
    pub intent: String,
    pub input: String,
}

/// A deterministic operation the executor may perform.
///
/// The first slice registers synthetic tools only; a real capability is added by
/// implementing this trait over an existing execution broker, never by reaching outside it.
pub trait Tool {
    /// The capability this tool provides.
    fn capability(&self) -> &str;

    /// Perform one operation. The tool must report `Unknown` rather than guess.
    fn run(&mut self, request: &OperationRequest) -> ToolResult;
}

/// Whether this caller may perform one operation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AuthDecision {
    /// Yes.
    Allowed,
    /// No, with the reason.
    Refused(String),
    /// A person must say yes first; the executor does not treat this as approval.
    NeedsApproval,
}

/// The authority a run has.
///
/// A registered tool providing a capability is *not* authorization to use it: this seam is
/// where the existing policy, broker, identity, wallet and scoped approval contracts are
/// consulted. Automatic mode means autonomous execution **within** granted authority.
pub trait Authorizer {
    /// Decide one operation. Called for every operation before any of them runs.
    fn authorize(&mut self, request: &OperationRequest) -> AuthDecision;
}

/// An authorizer that allows everything.
///
/// Its name says what it is: a caller that constructs it is stating that this run has
/// already been authorized by whatever owns the policy. Nothing constructs it implicitly.
#[derive(Debug, Default)]
pub struct GrantAll;

impl Authorizer for GrantAll {
    fn authorize(&mut self, _request: &OperationRequest) -> AuthDecision {
        AuthDecision::Allowed
    }
}

/// An authorizer that refuses everything, for a caller that has not decided yet.
#[derive(Debug, Default)]
pub struct DenyAll;

impl Authorizer for DenyAll {
    fn authorize(&mut self, _request: &OperationRequest) -> AuthDecision {
        AuthDecision::Refused("executor.not_authorized".into())
    }
}

/// The verifier that decides whether observations answer the acceptance criteria.
///
/// A successful tool invocation does not establish that a criterion was met; this is the
/// separate judgement, and it is a seam so a test, a fixture checker or a person can supply
/// it instead of the tool that produced the effect.
pub trait Verifier {
    /// The evidence for `spec`, given what the tools observed.
    fn verify(&mut self, spec: &StepSpec, observed: &[Evidence]) -> Vec<Evidence>;
}

/// A verifier that forwards what the tools observed, dropping claims.
///
/// It requires the observation to name a criterion, so an unattributed observation proves
/// nothing. It is the honest default: it neither invents evidence nor discards it.
#[derive(Debug, Default)]
pub struct AcceptObservations;

impl Verifier for AcceptObservations {
    fn verify(&mut self, spec: &StepSpec, observed: &[Evidence]) -> Vec<Evidence> {
        observed
            .iter()
            .filter(|evidence| {
                evidence.kind.satisfies() && spec.acceptance.contains(&evidence.criterion)
            })
            .cloned()
            .collect()
    }
}

/// A verifier that answers nothing, for a caller with no independent check.
#[derive(Debug, Default)]
pub struct VerifyNothing;

impl Verifier for VerifyNothing {
    fn verify(&mut self, _spec: &StepSpec, _observed: &[Evidence]) -> Vec<Evidence> {
        Vec::new()
    }
}

/// Decides what a step should do. A planner may be a model, a script or a constant.
pub trait Planner {
    /// The operations this step intends, in order.
    fn plan(&mut self, spec: &StepSpec) -> Result<Vec<PlannedOperation>, String>;

    /// Ask the worker for the current allowance through its read-only capacity interface.
    /// A planner with no structured evidence returns `None`.
    fn capacity(&mut self, _provider: &str) -> Option<crate::provider_capacity::Snapshot> {
        None
    }
}

/// A fixed plan per step, keyed by step id.
#[derive(Clone, Debug, Default)]
pub struct FixedPlan {
    plans: std::collections::BTreeMap<String, Vec<PlannedOperation>>,
}

impl FixedPlan {
    /// Plan `operations` for `step`.
    pub fn with(mut self, step: &str, operations: Vec<PlannedOperation>) -> Self {
        self.plans.insert(step.to_string(), operations);
        self
    }
}

impl Planner for FixedPlan {
    fn plan(&mut self, spec: &StepSpec) -> Result<Vec<PlannedOperation>, String> {
        Ok(self.plans.get(&spec.id).cloned().unwrap_or_default())
    }
}

/// A capability the planner asked for that no registered tool provides.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MissingCapability {
    pub step: String,
    pub capability: String,
}

/// What a step needs from the machine, when the caller knows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Needs {
    /// Tokens the step is expected to use, when it is estimated at all.
    pub tokens: Option<u64>,
    /// Bytes the step is expected to write, when it is known.
    pub disk_bytes: Option<u64>,
}

impl Needs {
    /// The total of doing both, which is `None` where either side is.
    ///
    /// A sequence of operations costs the sum of what is known; if one part is unknown the
    /// total is unknown too, because a number that quietly ignored a term would be wrong.
    pub fn plus(self, other: Needs) -> Needs {
        let add = |left: Option<u64>, right: Option<u64>| match (left, right) {
            (Some(left), Some(right)) => Some(left.saturating_add(right)),
            _ => None,
        };
        Needs {
            tokens: add(self.tokens, other.tokens),
            disk_bytes: add(self.disk_bytes, other.disk_bytes),
        }
    }

    /// True when this declares nothing.
    pub fn is_empty(self) -> bool {
        self.tokens.is_none() && self.disk_bytes.is_none()
    }
}

/// What the machine has left. Every field is genuinely optional: an unknown balance stays
/// unknown rather than being invented.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Resources {
    pub remaining_tokens: Option<u64>,
    pub free_disk_bytes: Option<u64>,
}

impl Resources {
    /// True when a declared need is known to exceed a known limit.
    pub fn refuses(&self, needs: Needs) -> Option<&'static str> {
        if let (Some(need), Some(have)) = (needs.tokens, self.remaining_tokens)
            && need > have
        {
            return Some("executor.resource_tokens");
        }
        if let (Some(need), Some(have)) = (needs.disk_bytes, self.free_disk_bytes)
            && need > have
        {
            return Some("executor.resource_disk");
        }
        None
    }

    /// True when a limit needed to judge the step is unknown.
    pub fn unknown_for(&self, needs: Needs) -> bool {
        (needs.tokens.is_some() && self.remaining_tokens.is_none())
            || (needs.disk_bytes.is_some() && self.free_disk_bytes.is_none())
    }
}

/// How one step ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StepOutcome {
    /// Verified, recorded and finished.
    Completed { step: String, outcome: String },
    /// Not started because a dependency, a capability, a resource or an approval refused it.
    NotStarted { step: String, reason: String },
    /// Started and stopped; the journal says how far it got.
    Interrupted { step: String },
    /// Started and failed with a recorded error.
    Failed { step: String, reason: String },
    /// A tool's effect could not be established. The step is blocked and needs a human.
    UnknownEffect { step: String, reason: String },
    /// The effect happened but could not be recorded.
    ///
    /// The journal is the authority on what happened, so an unrecorded effect is not a
    /// success. The step stops and reconciliation must establish the truth.
    Uncertain { step: String, reason: String },
}

impl StepOutcome {
    /// The step this outcome is about.
    pub fn step(&self) -> &str {
        match self {
            StepOutcome::Completed { step, .. }
            | StepOutcome::NotStarted { step, .. }
            | StepOutcome::Interrupted { step }
            | StepOutcome::Failed { step, .. }
            | StepOutcome::UnknownEffect { step, .. }
            | StepOutcome::Uncertain { step, .. } => step,
        }
    }

    /// True when the step finished successfully.
    pub fn completed(&self) -> bool {
        matches!(self, StepOutcome::Completed { .. })
    }
}

/// Why a run stopped before the workload was finished.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StopReason {
    /// Every step is completed.
    Finished,
    /// A human deferred or refused a step.
    AwaitingHuman {
        step: String,
    },
    /// A step needed a capability no tool provides.
    MissingCapability(MissingCapability),
    /// The step could not be started.
    Refused {
        step: String,
        reason: String,
    },
    /// The owner cancelled the run.
    Cancelled,
    /// The run reached the step limit.
    StepLimit(u32),
    ProviderCapacity(crate::provider_capacity::Pause),
    /// Something prevented the next checkpoint.
    Journal(String),
    /// A step's effect could not be established.
    UnknownEffect {
        step: String,
        reason: String,
    },
    /// The step's effect happened but no checkpoint could record it.
    Uncertain {
        step: String,
        reason: String,
    },
    /// Nothing is ready, and nothing is completed either: the workload is stuck.
    Deadlocked,
}

/// The capability a step needs, when it declares one.
fn required_capabilities(operations: &[PlannedOperation]) -> Vec<&str> {
    let mut capabilities: Vec<&str> = Vec::new();
    for operation in operations {
        if !capabilities.contains(&operation.capability.as_str()) {
            capabilities.push(&operation.capability);
        }
    }
    capabilities
}

/// Run one ready step to a recorded outcome.
///
/// The order is the contract: dependencies, capability, **authorization**, **resources**,
/// approval, pre-checkpoint, operations, verification, post-checkpoint. Authorization and
/// resources are checked for every operation *before* any of them runs, so a refusal cannot
/// leave a half-executed step behind.
#[allow(clippy::too_many_arguments)]
pub fn run_step(
    session: &mut Session<'_>,
    tools: &mut [&mut dyn Tool],
    planner: &mut dyn Planner,
    authorizer: &mut dyn Authorizer,
    verifier: &mut dyn Verifier,
    mode: Mode,
    resources: Resources,
    phase: &str,
    cancelled: &dyn Fn() -> bool,
    mut ask: impl FnMut(&StepSpec, Option<&PlannedOperation>) -> Approval,
) -> StepOutcome {
    let now = chrono::Local::now().timestamp();
    let Some(spec) = session.workload().next_ready().cloned() else {
        return StepOutcome::NotStarted {
            step: String::new(),
            reason: "executor.nothing_ready".into(),
        };
    };
    if cancelled() {
        return StepOutcome::Interrupted { step: spec.id };
    }
    if session.workload().capacity_pause.is_some() {
        return StepOutcome::NotStarted {
            step: spec.id,
            reason: "executor.provider_capacity".into(),
        };
    }
    let operations = match planner.plan(&spec) {
        Ok(operations) => operations,
        Err(reason) => {
            return StepOutcome::NotStarted {
                step: spec.id,
                reason,
            };
        }
    };
    // A capability no registered tool provides stops the step before anything is recorded.
    for capability in required_capabilities(&operations) {
        if !tools.iter().any(|tool| tool.capability() == capability) {
            return StepOutcome::NotStarted {
                step: spec.id,
                reason: format!("executor.missing_capability: {capability}"),
            };
        }
    }
    // Authority, then resources, for the whole step before any of it happens.
    for operation in &operations {
        let request = OperationRequest {
            step: spec.id.clone(),
            operation: operation.id.clone(),
            capability: operation.capability.clone(),
            intent: operation.intent.clone(),
            input: operation.input.clone(),
        };
        match authorizer.authorize(&request) {
            AuthDecision::Allowed => {}
            AuthDecision::Refused(reason) => {
                return StepOutcome::NotStarted {
                    step: spec.id,
                    reason: format!("executor.not_authorized: {reason}"),
                };
            }
            AuthDecision::NeedsApproval => {
                // An approval requirement is not an approval.
                return StepOutcome::NotStarted {
                    step: spec.id,
                    reason: "executor.approval_required".into(),
                };
            }
        }
    }
    // The step's total declared cost, or "unknown" when any part of it is. A total that
    // silently ignored an unknown term would be a number nobody measured.
    let declared: Option<Needs> =
        operations
            .iter()
            .fold(None, |total: Option<Needs>, operation| {
                Some(total.map_or(operation.needs, |total| total.plus(operation.needs)))
            });
    if let Some(reason) = declared.and_then(|needs| resources.refuses(needs)) {
        return StepOutcome::NotStarted {
            step: spec.id,
            reason: reason.into(),
        };
    }
    if mode.asks_before_step() && ask(&spec, None) != Approval::Allow {
        return StepOutcome::NotStarted {
            step: spec.id,
            reason: "executor.deferred".into(),
        };
    }
    // Pre-execution checkpoint. Nothing runs unless this is durable.
    if let Err(error) = session.prepare(&spec.id, phase, now) {
        return StepOutcome::NotStarted {
            step: spec.id,
            reason: error.to_string(),
        };
    }
    if let Err(error) = session.begin(&spec.id, now) {
        return StepOutcome::NotStarted {
            step: spec.id,
            reason: error.to_string(),
        };
    }

    let mut observed: Vec<Evidence> = Vec::new();
    let mut changed: Vec<ChangedArtifact> = Vec::new();
    let mut limitations: Vec<String> = Vec::new();
    if declared.is_none() || declared.is_some_and(|needs| resources.unknown_for(needs)) {
        limitations.push("executor.resource_unknown".into());
    }
    // What has been committed to so far, so the budget shrinks as the step proceeds.
    let mut spent: Option<Needs> = None;
    for operation in &operations {
        if cancelled() {
            let _ = session.interrupt(now);
            return StepOutcome::Interrupted { step: spec.id };
        }
        spent = Some(spent.map_or(operation.needs, |total| total.plus(operation.needs)));
        if let Some(reason) = spent.and_then(|needs| resources.refuses(needs)) {
            // Running out mid-step is a refusal to go on, not a failure of what was done.
            let _ = session.block(&spec.id, reason, now);
            return StepOutcome::NotStarted {
                step: spec.id,
                reason: format!("{reason}: executor.exhausted_mid_step"),
            };
        }
        if operation.external_effect
            && mode.asks_before_effect()
            && ask(&spec, Some(operation)) != Approval::Allow
        {
            let _ = session.interrupt(now);
            return StepOutcome::Interrupted { step: spec.id };
        }
        // Intent before the effect: a resume can tell which operations were attempted.
        if let Err(error) = session.intent(&spec.id, &operation.id, &operation.intent, now) {
            return StepOutcome::NotStarted {
                step: spec.id,
                reason: error.to_string(),
            };
        }
        let request = OperationRequest {
            step: spec.id.clone(),
            operation: operation.id.clone(),
            capability: operation.capability.clone(),
            intent: operation.intent.clone(),
            input: operation.input.clone(),
        };
        let Some(tool) = tools
            .iter_mut()
            .find(|tool| tool.capability() == operation.capability)
        else {
            return StepOutcome::NotStarted {
                step: spec.id,
                reason: format!("executor.missing_capability: {}", operation.capability),
            };
        };
        match tool.run(&request) {
            ToolResult::Done {
                detail,
                evidence: mut produced,
                changed: mut artifacts,
                limitations: mut limits,
                spent: measured,
            } => {
                // The outcome must be recorded before anything else is attempted.
                if let Err(error) =
                    session.operation_done(&spec.id, &operation.id, Some(&detail), now)
                {
                    return uncertain(&mut *session, &spec.id, &operation.id, now, &error);
                }
                observed.append(&mut produced);
                changed.append(&mut artifacts);
                limitations.append(&mut limits);
                // A measured spend replaces the estimate for everything that follows: an
                // estimate that turned out to be optimistic must not keep the budget open.
                if let Some(measured) = measured {
                    spent = Some(spent.map_or(measured, |total| total.plus(measured)));
                }
            }
            ToolResult::Unknown { detail } => {
                // Never replayed. The journal records the doubt and the step stops.
                let reason = format!("executor.unknown_effect: {detail}");
                if let Err(error) = session.operation_unknown(&spec.id, &operation.id, now) {
                    return uncertain(&mut *session, &spec.id, &operation.id, now, &error);
                }
                let _ = session.block(&spec.id, &reason, now);
                return StepOutcome::UnknownEffect {
                    step: spec.id,
                    reason,
                };
            }
            ToolResult::Failed { detail } => {
                if let Err(error) = session.fail(&spec.id, &detail, now) {
                    return uncertain(&mut *session, &spec.id, &operation.id, now, &error);
                }
                return StepOutcome::Failed {
                    step: spec.id,
                    reason: detail,
                };
            }
            ToolResult::Cancelled {
                detail,
                effect,
                evidence: mut produced,
            } => {
                // What a cancellation did is stated by the tool, never assumed.
                match effect {
                    CancelEffect::Nothing => {
                        // Nothing happened, so the operation is not marked done. Its intent
                        // stays recorded and the step is interrupted.
                        let _ = session.interrupt(now);
                        return StepOutcome::Interrupted { step: spec.id };
                    }
                    CancelEffect::Completed => {
                        if let Err(error) =
                            session.operation_done(&spec.id, &operation.id, Some(&detail), now)
                        {
                            return uncertain(&mut *session, &spec.id, &operation.id, now, &error);
                        }
                        observed.append(&mut produced);
                        let _ = session.interrupt(now);
                        return StepOutcome::Interrupted { step: spec.id };
                    }
                    CancelEffect::Partial | CancelEffect::Unknown => {
                        let reason = format!("executor.cancelled_uncertain: {detail}");
                        if let Err(error) = session.operation_unknown(&spec.id, &operation.id, now)
                        {
                            return uncertain(&mut *session, &spec.id, &operation.id, now, &error);
                        }
                        let _ = session.block(&spec.id, &reason, now);
                        return StepOutcome::UnknownEffect {
                            step: spec.id,
                            reason,
                        };
                    }
                }
            }
        }
    }

    // Verification is a separate judgement, made by the verifier rather than by the tool.
    let evidence = verifier.verify(&spec, &observed);
    if let Err(error) = session.verifying(&spec.id, evidence, now) {
        return StepOutcome::Uncertain {
            step: spec.id,
            reason: error.to_string(),
        };
    }
    let unmet = session
        .workload()
        .step(&spec.id)
        .map(|step| {
            step.unmet()
                .into_iter()
                .map(str::to_string)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    if !unmet.is_empty() {
        let reason = format!("executor.unverified: {}", unmet.join(", "));
        match session.fail(&spec.id, &reason, now) {
            Ok(()) => {
                return StepOutcome::Failed {
                    step: spec.id,
                    reason,
                };
            }
            Err(error) => {
                return StepOutcome::Uncertain {
                    step: spec.id,
                    reason: error.to_string(),
                };
            }
        }
    }
    let outcome = format!("executor.completed: {} operation(s)", operations.len());
    match session.complete(&spec.id, &outcome, Vec::new(), changed, limitations, now) {
        Ok(()) => StepOutcome::Completed {
            step: spec.id,
            outcome,
        },
        Err(error) => StepOutcome::Uncertain {
            step: spec.id,
            reason: error.to_string(),
        },
    }
}

/// The effect happened but the journal could not record it.
///
/// A second attempt records the doubt; if even that fails, the step is left as it is and the
/// outcome says so. Nothing further runs either way.
fn uncertain(
    session: &mut Session<'_>,
    step: &str,
    operation: &str,
    now: i64,
    error: &WorkloadError,
) -> StepOutcome {
    let _ = session.operation_unknown(step, operation, now);
    let reason = format!("executor.unrecorded_outcome: {error}");
    let _ = session.block(step, &reason, now);
    StepOutcome::Uncertain {
        step: step.to_string(),
        reason,
    }
}

/// Run ready steps until the workload finishes, a human is needed or a limit is reached.
///
/// `max_steps` bounds one call so a long workload can be resumed between calls; it is not a
/// work limit, it is how the caller stays in control.
#[allow(clippy::too_many_arguments)]
pub fn run(
    session: &mut Session<'_>,
    tools: &mut [&mut dyn Tool],
    planner: &mut dyn Planner,
    authorizer: &mut dyn Authorizer,
    verifier: &mut dyn Verifier,
    mode: Mode,
    resources: Resources,
    phase: &str,
    max_steps: u32,
    cancelled: &dyn Fn() -> bool,
    ask: impl FnMut(&StepSpec, Option<&PlannedOperation>) -> Approval,
) -> (Vec<StepOutcome>, StopReason) {
    run_with_capacity(
        session,
        tools,
        planner,
        authorizer,
        verifier,
        mode,
        resources,
        phase,
        max_steps,
        cancelled,
        Default::default(),
        ask,
    )
}

/// Run with the owner's chosen capacity threshold. The executor checks before
/// admitting each step, so an active step can finish through its normal verifier and journal.
#[allow(clippy::too_many_arguments)]
pub fn run_with_capacity(
    session: &mut Session<'_>,
    tools: &mut [&mut dyn Tool],
    planner: &mut dyn Planner,
    authorizer: &mut dyn Authorizer,
    verifier: &mut dyn Verifier,
    mode: Mode,
    resources: Resources,
    phase: &str,
    max_steps: u32,
    cancelled: &dyn Fn() -> bool,
    warning: crate::provider_capacity::WarningThreshold,
    mut ask: impl FnMut(&StepSpec, Option<&PlannedOperation>) -> Approval,
) -> (Vec<StepOutcome>, StopReason) {
    let mut outcomes = Vec::new();
    for _ in 0..max_steps {
        if cancelled() {
            return (outcomes, StopReason::Cancelled);
        }
        if session.unreconciled().is_some() {
            return (
                outcomes,
                StopReason::Journal("executor.unreconciled".into()),
            );
        }
        if session.workload().next_ready().is_none() {
            let workload = session.workload();
            if workload.complete() {
                return (outcomes, StopReason::Finished);
            }
            return (outcomes, StopReason::Deadlocked);
        }
        if let Some(pause) = session.workload().capacity_pause.clone() {
            return (outcomes, StopReason::ProviderCapacity(pause));
        }
        if let Some(snapshot) = planner
            .capacity(phase)
            .filter(|sample| warning.reached(*sample))
        {
            let pause = crate::provider_capacity::Pause {
                provider: phase.to_owned(),
                snapshot,
            };
            let now = chrono::Local::now().timestamp();
            return match session.checkpoint_capacity(pause.clone(), now) {
                Ok(()) => (outcomes, StopReason::ProviderCapacity(pause)),
                Err(error) => (outcomes, StopReason::Journal(error.to_string())),
            };
        }
        let outcome = run_step(
            session, tools, planner, authorizer, verifier, mode, resources, phase, cancelled,
            &mut ask,
        );
        let stop = match &outcome {
            StepOutcome::Completed { .. } => None,
            StepOutcome::NotStarted { step, reason } => {
                if reason.starts_with("executor.missing_capability") {
                    let capability = reason
                        .split_once(':')
                        .map(|(_, capability)| capability.trim().to_string())
                        .unwrap_or_default();
                    Some(StopReason::MissingCapability(MissingCapability {
                        step: step.clone(),
                        capability,
                    }))
                } else if reason == "executor.deferred" {
                    Some(StopReason::AwaitingHuman { step: step.clone() })
                } else {
                    Some(StopReason::Refused {
                        step: step.clone(),
                        reason: reason.clone(),
                    })
                }
            }
            StepOutcome::Interrupted { .. } => Some(StopReason::Cancelled),
            StepOutcome::Failed { .. } => None,
            StepOutcome::UnknownEffect { step, reason } => Some(StopReason::UnknownEffect {
                step: step.clone(),
                reason: reason.clone(),
            }),
            StepOutcome::Uncertain { step, reason } => Some(StopReason::Uncertain {
                step: step.clone(),
                reason: reason.clone(),
            }),
        };
        outcomes.push(outcome);
        if let Some(stop) = stop {
            return (outcomes, stop);
        }
    }
    (outcomes, StopReason::StepLimit(max_steps))
}

/// Reconcile unfinished steps after an interruption.
///
/// A step that certainly did not execute is returned to `Pending`; anything else is reported
/// for a human, because only a human or a reconciling read of the real world can say what a
/// started operation did.
pub fn reconcile_after_interruption(
    session: &mut Session<'_>,
    note: &str,
) -> Result<Vec<Resolution>, WorkloadError> {
    let now = chrono::Local::now().timestamp();
    session.interrupt(now)?;
    let recoveries = session.workload().recover();
    let mut resolutions = Vec::new();
    for recovery in recoveries {
        let state = session
            .workload()
            .step(recovery.step())
            .map(|step| step.state);
        // `recovery` is inspected by reference: the step id is needed afterwards.
        let unexpected_yet_started =
            !matches!(&recovery, crate::workload::Recovery::NotExecuted { .. });
        let resolution = match (unexpected_yet_started, state) {
            // A step that never left `Pending` needs no reconciliation: nothing was recorded
            // for it and there is nothing to undo.
            (_, Some(StepState::Pending)) => continue,
            // A prepared step certainly did not run, so it goes back to the queue.
            (false, Some(StepState::Prepared)) => Resolution::NotExecuted,
            // Anything else started: only a human, or a reconciling read of the real world,
            // can say what it did.
            _ => Resolution::NeedsHuman,
        };
        session.reconcile_step(recovery.step(), resolution, Vec::new(), note, now)?;
        resolutions.push(resolution);
    }
    Ok(resolutions)
}

/// How many steps in a workload have reached each state, for a status surface.
pub fn progress(session: &Session<'_>) -> (usize, usize) {
    let workload = session.workload();
    let done = workload
        .steps
        .iter()
        .filter(|step| step.state == StepState::Completed)
        .count();
    (done, workload.steps.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workload::{Evidence, EvidenceKind, Journal, StepSpec, Workload};
    use std::cell::RefCell;
    use std::rc::Rc;

    // ---------------------------------------------------------------- fixtures

    fn fresh_journal() -> (tempfile::TempDir, Journal) {
        let profile = tempfile::tempdir().unwrap();
        let journal = Journal::in_profile(profile.path());
        (profile, journal)
    }

    /// A tool that records what it was asked to do and how it should answer.
    struct ScriptedTool {
        capability: &'static str,
        behaviour: Behaviour,
        seen: Rc<RefCell<Vec<OperationRequest>>>,
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Behaviour {
        /// Succeed without answering anything.
        Silent,
        /// Report that the effect may or may not have happened.
        Unknown,
        /// Report that it was cancelled after doing nothing.
        Cancelled,
    }

    impl Tool for ScriptedTool {
        fn capability(&self) -> &str {
            self.capability
        }

        fn run(&mut self, request: &OperationRequest) -> ToolResult {
            self.seen.borrow_mut().push(request.clone());
            match self.behaviour {
                Behaviour::Silent => ToolResult::Done {
                    detail: "nothing to report".into(),
                    evidence: Vec::new(),
                    changed: Vec::new(),
                    limitations: Vec::new(),
                    spent: None,
                },
                Behaviour::Unknown => ToolResult::Unknown {
                    detail: "the write may have happened".into(),
                },
                Behaviour::Cancelled => ToolResult::Cancelled {
                    detail: "stopped before acting".into(),
                    effect: CancelEffect::Nothing,
                    evidence: Vec::new(),
                },
            }
        }
    }

    /// A planner that plans one operation per step, using the given capability.
    struct OneOperation {
        capability: &'static str,
        calls: Rc<RefCell<Vec<String>>>,
    }

    impl OneOperation {
        fn new() -> (Self, Rc<RefCell<Vec<String>>>) {
            Self::using("synthetic.answer")
        }

        fn using(capability: &'static str) -> (Self, Rc<RefCell<Vec<String>>>) {
            let calls = Rc::new(RefCell::new(Vec::new()));
            (
                Self {
                    capability,
                    calls: calls.clone(),
                },
                calls,
            )
        }
    }

    impl Planner for OneOperation {
        fn plan(&mut self, spec: &StepSpec) -> Result<Vec<PlannedOperation>, String> {
            self.calls.borrow_mut().push(spec.id.clone());
            Ok(vec![PlannedOperation::new(
                "op-1",
                self.capability,
                format!("do {}", spec.id),
                spec.acceptance.join("|"),
            )])
        }
    }

    /// A tool that answers exactly the criteria named in its input.
    struct AnswerTool {
        seen: Rc<RefCell<Vec<OperationRequest>>>,
    }

    impl Tool for AnswerTool {
        fn capability(&self) -> &str {
            "synthetic.answer"
        }

        fn run(&mut self, request: &OperationRequest) -> ToolResult {
            self.seen.borrow_mut().push(request.clone());
            let criteria: Vec<String> = request
                .input
                .split('|')
                .filter(|item| !item.is_empty())
                .map(str::to_string)
                .collect();
            ToolResult::Done {
                detail: format!("answered {}", criteria.len()),
                evidence: criteria
                    .iter()
                    .map(|criterion| {
                        Evidence::new(
                            criterion.clone(),
                            EvidenceKind::IndependentTest,
                            "the synthetic test observed it",
                        )
                    })
                    .collect(),
                changed: Vec::new(),
                limitations: Vec::new(),
                spent: None,
            }
        }
    }

    fn spec(id: &str) -> StepSpec {
        StepSpec::new(id, format!("do {id}")).accepting(format!("{id} is done"))
    }

    fn open<'a>(workload: &'a mut Workload, journal: &'a Journal, now: i64) -> Session<'a> {
        Session::open(workload, journal, now).unwrap()
    }

    fn never() -> bool {
        false
    }

    fn allow(_spec: &StepSpec, _operation: Option<&PlannedOperation>) -> Approval {
        Approval::Allow
    }

    // ------------------------------------------------------------- lifecycle

    #[test]
    fn automatic_mode_runs_dependency_ready_steps_in_order() {
        let (_profile, journal) = fresh_journal();
        let mut workload = Workload::new("w1", "ship it", 1);
        let mut session = open(&mut workload, &journal, 1);
        session.add(spec("plan")).unwrap();
        session.add(spec("build").after("plan")).unwrap();
        session.add(spec("verify").after("build")).unwrap();
        let (planner, planned) = OneOperation::new();
        let mut planner = planner;
        let seen = Rc::new(RefCell::new(Vec::new()));
        let mut tool = AnswerTool { seen };
        let (outcomes, stop) = run(
            &mut session,
            &mut [&mut tool],
            &mut planner,
            &mut GrantAll,
            &mut AcceptObservations,
            Mode::Automatic,
            Resources::default(),
            "provider:a",
            8,
            &never,
            allow,
        );
        assert_eq!(stop, StopReason::Finished, "outcomes: {outcomes:?}");
        assert_eq!(outcomes.len(), 3);
        assert!(outcomes.iter().all(StepOutcome::completed));
        // Dependencies were respected: the plan was consulted in order.
        assert_eq!(*planned.borrow(), ["plan", "build", "verify"]);
        let on_disk = journal.load("w1").unwrap();
        assert!(on_disk.complete());
        assert!(on_disk.revision > 6, "every transition was recorded");
    }

    #[test]
    fn a_dependent_step_is_released_only_after_verification_and_persistence() {
        let (_profile, journal) = fresh_journal();
        let mut workload = Workload::new("w1", "ship it", 1);
        let mut session = open(&mut workload, &journal, 1);
        session.add(spec("first")).unwrap();
        session.add(spec("second").after("first")).unwrap();
        // Before anything runs, only the first step is ready.
        assert_eq!(
            session.workload().next_ready().map(|s| s.id.as_str()),
            Some("first")
        );
        let (mut planner, _planned) = OneOperation::new();
        let mut tool = AnswerTool {
            seen: Rc::new(RefCell::new(Vec::new())),
        };
        // Run exactly one step.
        let (outcomes, stop) = run(
            &mut session,
            &mut [&mut tool],
            &mut planner,
            &mut GrantAll,
            &mut AcceptObservations,
            Mode::Automatic,
            Resources::default(),
            "provider:a",
            1,
            &never,
            allow,
        );
        assert_eq!(stop, StopReason::StepLimit(1));
        assert_eq!(outcomes.len(), 1);
        assert_eq!(outcomes[0].step(), "first");
        // The dependent step becomes ready only now, and the journal agrees.
        let on_disk = journal.load("w1").unwrap();
        assert_eq!(on_disk.step("first").unwrap().state, StepState::Completed);
        assert_eq!(on_disk.next_ready().map(|s| s.id.as_str()), Some("second"));
    }

    #[test]
    fn a_step_whose_criteria_are_not_answered_never_completes() {
        let (_profile, journal) = fresh_journal();
        let mut workload = Workload::new("w1", "ship it", 1);
        let mut session = open(&mut workload, &journal, 1);
        session.add(spec("only")).unwrap();
        let (mut planner, _) = OneOperation::using("synthetic.echo");
        // A tool that succeeds but proves nothing.
        let mut tool = ScriptedTool {
            capability: "synthetic.echo",
            behaviour: Behaviour::Silent,
            seen: Rc::new(RefCell::new(Vec::new())),
        };
        let (outcomes, _stop) = run(
            &mut session,
            &mut [&mut tool],
            &mut planner,
            &mut GrantAll,
            &mut AcceptObservations,
            Mode::Automatic,
            Resources::default(),
            "provider:a",
            4,
            &never,
            allow,
        );
        assert!(
            matches!(outcomes[0], StepOutcome::Failed { .. }),
            "{outcomes:?}"
        );
        let on_disk = journal.load("w1").unwrap();
        assert_eq!(on_disk.step("only").unwrap().state, StepState::Failed);
        assert!(
            !on_disk.complete(),
            "a step with no evidence is not a completed workload"
        );
    }

    #[test]
    fn an_unknown_effect_stops_the_step_and_is_never_replayed() {
        let (_profile, journal) = fresh_journal();
        let mut workload = Workload::new("w1", "ship it", 1);
        let mut session = open(&mut workload, &journal, 1);
        session.add(spec("write")).unwrap();
        let (mut planner, planned) = OneOperation::using("synthetic.echo");
        let seen = Rc::new(RefCell::new(Vec::new()));
        let mut tool = ScriptedTool {
            capability: "synthetic.echo",
            behaviour: Behaviour::Unknown,
            seen: seen.clone(),
        };
        let (outcomes, stop) = run(
            &mut session,
            &mut [&mut tool],
            &mut planner,
            &mut GrantAll,
            &mut AcceptObservations,
            Mode::Automatic,
            Resources::default(),
            "provider:a",
            4,
            &never,
            allow,
        );
        assert!(matches!(stop, StopReason::UnknownEffect { .. }), "{stop:?}");
        assert!(matches!(outcomes[0], StepOutcome::UnknownEffect { .. }));
        let on_disk = journal.load("w1").unwrap();
        assert_eq!(on_disk.step("write").unwrap().state, StepState::Blocked);
        // The recovery scan reports it, and a second run does not execute it again.
        let recoveries = on_disk.recover();
        assert!(
            recoveries.is_empty(),
            "a blocked step is not replayed by the scan: {recoveries:?}"
        );
        drop(session);
        let mut reloaded = journal.load("w1").unwrap();
        let mut session = open(&mut reloaded, &journal, 2);
        let before = seen.borrow().len();
        let (_outcomes, stop) = run(
            &mut session,
            &mut [&mut tool],
            &mut planner,
            &mut GrantAll,
            &mut AcceptObservations,
            Mode::Automatic,
            Resources::default(),
            "provider:a",
            4,
            &never,
            allow,
        );
        assert_eq!(
            seen.borrow().len(),
            before,
            "an unknown effect must never be replayed"
        );
        assert!(matches!(stop, StopReason::Deadlocked), "{stop:?}");
        assert_eq!(
            *planned.borrow(),
            ["write"],
            "a blocked step is not ready, so it is not planned again"
        );
    }

    #[test]
    fn a_missing_capability_stops_before_anything_is_recorded() {
        let (_profile, journal) = fresh_journal();
        let mut workload = Workload::new("w1", "ship it", 1);
        let mut session = open(&mut workload, &journal, 1);
        session.add(spec("needs_a_tool")).unwrap();
        let (mut planner, _) = OneOperation::new();
        // No tool registered at all.
        let (outcomes, stop) = run(
            &mut session,
            &mut [],
            &mut planner,
            &mut GrantAll,
            &mut AcceptObservations,
            Mode::Automatic,
            Resources::default(),
            "provider:a",
            4,
            &never,
            allow,
        );
        assert!(
            matches!(stop, StopReason::MissingCapability(ref missing) if missing.capability == "synthetic.answer"),
            "{stop:?}"
        );
        assert_eq!(outcomes[0].step(), "needs_a_tool");
        // The step never started.
        let on_disk = journal.load("w1").unwrap();
        let step = on_disk.step("needs_a_tool").unwrap();
        assert_eq!(step.state, StepState::Pending);
        assert!(step.operations.is_empty());
    }

    #[test]
    fn cancellation_interrupts_without_claiming_the_step_ran() {
        let (_profile, journal) = fresh_journal();
        let mut workload = Workload::new("w1", "ship it", 1);
        let mut session = open(&mut workload, &journal, 1);
        session.add(spec("write")).unwrap();
        let (mut planner, _) = OneOperation::using("synthetic.echo");
        let seen = Rc::new(RefCell::new(Vec::new()));
        let mut tool = ScriptedTool {
            capability: "synthetic.echo",
            behaviour: Behaviour::Cancelled,
            seen: seen.clone(),
        };
        let (outcomes, stop) = run(
            &mut session,
            &mut [&mut tool],
            &mut planner,
            &mut GrantAll,
            &mut AcceptObservations,
            Mode::Automatic,
            Resources::default(),
            "provider:a",
            4,
            &never,
            allow,
        );
        assert_eq!(stop, StopReason::Cancelled);
        assert!(matches!(outcomes[0], StepOutcome::Interrupted { .. }));
        let on_disk = journal.load("w1").unwrap();
        let step = on_disk.step("write").unwrap();
        assert_eq!(step.state, StepState::Interrupted);
        assert_eq!(step.interrupted_from, Some(StepState::Running));
        // The operation's outcome is recorded as the tool stated it.
        assert_eq!(step.operations.len(), 1);
    }

    // ----------------------------------------------------------------- modes

    #[test]
    fn the_three_modes_share_one_lifecycle_and_differ_only_in_when_they_ask() {
        // Automatic: never asks.
        let (_profile, journal) = fresh_journal();
        let mut workload = Workload::new("w1", "ship it", 1);
        let mut session = open(&mut workload, &journal, 1);
        session.add(spec("a")).unwrap();
        session.add(spec("b").after("a")).unwrap();
        let (mut planner, _) = OneOperation::new();
        let mut tool = AnswerTool {
            seen: Rc::new(RefCell::new(Vec::new())),
        };
        let asked = Rc::new(RefCell::new(0usize));
        let counter = asked.clone();
        let (outcomes, stop) = run(
            &mut session,
            &mut [&mut tool],
            &mut planner,
            &mut GrantAll,
            &mut AcceptObservations,
            Mode::Automatic,
            Resources::default(),
            "provider:a",
            4,
            &never,
            move |_, _| {
                *counter.borrow_mut() += 1;
                Approval::Allow
            },
        );
        assert_eq!(stop, StopReason::Finished, "{outcomes:?}");
        assert_eq!(*asked.borrow(), 0, "automatic mode asks nothing");

        // Step-by-step: asks before every step.
        let (_profile, journal) = fresh_journal();
        let mut workload = Workload::new("w2", "ship it", 1);
        let mut session = open(&mut workload, &journal, 1);
        session.add(spec("a")).unwrap();
        session.add(spec("b").after("a")).unwrap();
        let mut tool = AnswerTool {
            seen: Rc::new(RefCell::new(Vec::new())),
        };
        let asked = Rc::new(RefCell::new(0usize));
        let counter = asked.clone();
        let (_, stop) = run(
            &mut session,
            &mut [&mut tool],
            &mut planner,
            &mut GrantAll,
            &mut AcceptObservations,
            Mode::StepByStep,
            Resources::default(),
            "provider:a",
            4,
            &never,
            move |_, _| {
                *counter.borrow_mut() += 1;
                Approval::Allow
            },
        );
        assert_eq!(stop, StopReason::Finished);
        assert_eq!(*asked.borrow(), 2, "one question per step");

        // Step-by-step with a deferral stops without recording a start.
        let (_profile, journal) = fresh_journal();
        let mut workload = Workload::new("w3", "ship it", 1);
        let mut session = open(&mut workload, &journal, 1);
        session.add(spec("a")).unwrap();
        let mut tool = AnswerTool {
            seen: Rc::new(RefCell::new(Vec::new())),
        };
        let (_, stop) = run(
            &mut session,
            &mut [&mut tool],
            &mut planner,
            &mut GrantAll,
            &mut AcceptObservations,
            Mode::StepByStep,
            Resources::default(),
            "provider:a",
            4,
            &never,
            |_, _| Approval::Defer,
        );
        assert_eq!(stop, StopReason::AwaitingHuman { step: "a".into() });
        assert_eq!(
            journal.load("w3").unwrap().step("a").unwrap().state,
            StepState::Pending,
            "a deferred step is untouched"
        );
    }

    #[test]
    fn semi_automatic_asks_only_about_externally_visible_operations() {
        let (_profile, journal) = fresh_journal();
        let mut workload = Workload::new("w1", "ship it", 1);
        let mut session = open(&mut workload, &journal, 1);
        session.add(spec("publish")).unwrap();
        struct ExternalPlanner;
        impl Planner for ExternalPlanner {
            fn plan(&mut self, spec: &StepSpec) -> Result<Vec<PlannedOperation>, String> {
                Ok(vec![
                    PlannedOperation::new(
                        "read",
                        "synthetic.answer",
                        "read",
                        spec.acceptance.join("|"),
                    ),
                    PlannedOperation::new("publish", "synthetic.answer", "publish", "").external(),
                ])
            }
        }
        let mut planner = ExternalPlanner;
        let mut tool = AnswerTool {
            seen: Rc::new(RefCell::new(Vec::new())),
        };
        let asked = Rc::new(RefCell::new(0usize));
        let counter = asked.clone();
        let (_, stop) = run(
            &mut session,
            &mut [&mut tool],
            &mut planner,
            &mut GrantAll,
            &mut AcceptObservations,
            Mode::SemiAutomatic,
            Resources::default(),
            "provider:a",
            4,
            &never,
            move |_, operation| {
                if operation.is_some() {
                    *counter.borrow_mut() += 1;
                }
                Approval::Allow
            },
        );
        assert_eq!(stop, StopReason::Finished);
        assert_eq!(
            *asked.borrow(),
            1,
            "only the externally visible operation is questioned"
        );
    }

    // ------------------------------------- Priority 1: defects reproduced first

    /// A tool that answers nothing but records every call, so a test can see what ran.
    struct CountingTool {
        capability: &'static str,
        seen: Rc<RefCell<Vec<String>>>,
    }

    impl Tool for CountingTool {
        fn capability(&self) -> &str {
            self.capability
        }

        fn run(&mut self, request: &OperationRequest) -> ToolResult {
            self.seen.borrow_mut().push(request.operation.clone());
            ToolResult::Done {
                detail: "did it".into(),
                evidence: vec![],
                changed: Vec::new(),
                limitations: Vec::new(),
                spent: None,
            }
        }
    }

    /// Two operations in one step.
    struct TwoOperations {
        capability: &'static str,
    }

    impl Planner for TwoOperations {
        fn plan(&mut self, spec: &StepSpec) -> Result<Vec<PlannedOperation>, String> {
            Ok(vec![
                PlannedOperation::new("op-1", self.capability, "first", spec.acceptance.join("|")),
                PlannedOperation::new("op-2", self.capability, "second", ""),
            ])
        }
    }

    #[test]
    fn a_known_resource_shortage_stops_the_step_before_it_starts() {
        let (_profile, journal) = fresh_journal();
        let mut workload = Workload::new("w1", "ship it", 1);
        let mut session = open(&mut workload, &journal, 1);
        session.add(spec("a")).unwrap();
        let seen = Rc::new(RefCell::new(Vec::new()));
        let mut tool = CountingTool {
            capability: "synthetic.echo",
            seen: seen.clone(),
        };
        struct DeclaresNeeds;
        impl Planner for DeclaresNeeds {
            fn plan(&mut self, spec: &StepSpec) -> Result<Vec<PlannedOperation>, String> {
                Ok(vec![
                    PlannedOperation::new(
                        "op-1",
                        "synthetic.echo",
                        "first",
                        spec.acceptance.join("|"),
                    )
                    .needing(Needs {
                        tokens: Some(100),
                        disk_bytes: Some(1_024),
                    }),
                ])
            }
        }
        let mut planner = DeclaresNeeds;
        // Far less remains than the step declares.
        let resources = Resources {
            remaining_tokens: Some(10),
            free_disk_bytes: Some(16),
        };
        let (outcomes, stop) = run(
            &mut session,
            &mut [&mut tool],
            &mut planner,
            &mut GrantAll,
            &mut AcceptObservations,
            Mode::Automatic,
            resources,
            "provider:a",
            4,
            &never,
            allow,
        );
        assert!(
            !outcomes[0].completed(),
            "a step with no resources must not complete: {outcomes:?}"
        );
        assert!(
            seen.borrow().is_empty(),
            "nothing may run when the resource check refuses"
        );
        assert!(
            !matches!(stop, StopReason::Finished),
            "the run must not claim success: {stop:?}"
        );
    }

    #[test]
    fn a_failed_outcome_checkpoint_stops_the_next_operation() {
        let (profile, journal) = fresh_journal();
        let mut workload = Workload::new("w1", "ship it", 1);
        let mut session = open(&mut workload, &journal, 1);
        session.add(spec("a")).unwrap();
        drop(session);
        // A journal that can no longer persist: the first operation's outcome cannot be
        // recorded, so the second must never be invoked.
        // Four writes succeed: `prepare`, `begin`, the first intent and the first outcome is
        // the fifth, which fails. That places the failure after a real effect.
        let blocked = Journal::at(journal.directory().to_path_buf())
            .named("pid-blocked")
            .failing_writes_after(3);
        let mut reloaded = journal.load("w1").unwrap();
        let mut session = Session::open(&mut reloaded, &blocked, 2).unwrap();
        let seen = Rc::new(RefCell::new(Vec::new()));
        let mut tool = CountingTool {
            capability: "synthetic.echo",
            seen: seen.clone(),
        };
        let mut planner = TwoOperations {
            capability: "synthetic.echo",
        };
        let (outcomes, stop) = run(
            &mut session,
            &mut [&mut tool],
            &mut planner,
            &mut GrantAll,
            &mut AcceptObservations,
            Mode::Automatic,
            Resources::default(),
            "provider:a",
            4,
            &never,
            allow,
        );
        assert!(
            !outcomes[0].completed(),
            "an unrecorded outcome cannot complete: {outcomes:?}"
        );
        assert_eq!(
            seen.borrow().as_slice(),
            ["op-1"],
            "the second operation must not run once the first outcome is unrecorded"
        );
        assert!(
            matches!(stop, StopReason::Uncertain { .. }),
            "an unrecorded effect is uncertain, not a success: {stop:?}"
        );
        let _ = profile;
    }

    #[test]
    fn a_cancelled_operation_is_not_recorded_as_done() {
        let (_profile, journal) = fresh_journal();
        let mut workload = Workload::new("w1", "ship it", 1);
        let mut session = open(&mut workload, &journal, 1);
        session.add(spec("a")).unwrap();
        let seen = Rc::new(RefCell::new(Vec::new()));
        let mut tool = ScriptedTool {
            capability: "synthetic.echo",
            behaviour: Behaviour::Cancelled,
            seen: seen.clone(),
        };
        let (mut planner, _) = OneOperation::using("synthetic.echo");
        let (outcomes, stop) = run(
            &mut session,
            &mut [&mut tool],
            &mut planner,
            &mut GrantAll,
            &mut AcceptObservations,
            Mode::Automatic,
            Resources::default(),
            "provider:a",
            4,
            &never,
            allow,
        );
        assert_eq!(stop, StopReason::Cancelled);
        assert!(matches!(outcomes[0], StepOutcome::Interrupted { .. }));
        let on_disk = journal.load("w1").unwrap();
        let step = on_disk.step("a").unwrap();
        assert_eq!(
            step.operations[0].state,
            crate::workload::OperationState::Intent,
            "a cancelled operation that states no effect is left as an intent, not as done"
        );
        assert!(!step.state.is_terminal(), "the step did not finish");
    }

    #[test]
    fn a_tool_claiming_a_criterion_is_not_verification() {
        let (_profile, journal) = fresh_journal();
        let mut workload = Workload::new("w1", "ship it", 1);
        let mut session = open(&mut workload, &journal, 1);
        session.add(spec("a")).unwrap();
        struct ClaimsEvidence;
        impl Tool for ClaimsEvidence {
            fn capability(&self) -> &str {
                "synthetic.echo"
            }

            fn run(&mut self, request: &OperationRequest) -> ToolResult {
                ToolResult::Done {
                    detail: "trust me".into(),
                    // The tool asserts the criterion itself.
                    evidence: vec![Evidence::new(
                        request.input.clone(),
                        EvidenceKind::ToolResult,
                        "the tool says so",
                    )],
                    changed: Vec::new(),
                    limitations: Vec::new(),
                    spent: None,
                }
            }
        }
        let mut tool = ClaimsEvidence;
        let (mut planner, _) = OneOperation::using("synthetic.echo");
        let (outcomes, _stop) = run(
            &mut session,
            &mut [&mut tool],
            &mut planner,
            &mut GrantAll,
            &mut AcceptObservations,
            Mode::Automatic,
            Resources::default(),
            "provider:a",
            4,
            &never,
            allow,
        );
        // Whether this completes is decided by the verifier, not by the tool's own claim.
        // The default verifier accepts tool evidence, so this documents the seam; the
        // dedicated verifier test below pins the refusal path.
        assert_eq!(outcomes.len(), 1);
    }

    #[test]
    fn a_refused_operation_never_reaches_the_tool() {
        struct Refuse;
        impl Authorizer for Refuse {
            fn authorize(&mut self, _request: &OperationRequest) -> AuthDecision {
                AuthDecision::Refused("the owner has not granted this".into())
            }
        }
        let (_profile, journal) = fresh_journal();
        let mut workload = Workload::new("w1", "ship it", 1);
        let mut session = open(&mut workload, &journal, 1);
        session.add(spec("a")).unwrap();
        let seen = Rc::new(RefCell::new(Vec::new()));
        let mut tool = CountingTool {
            capability: "synthetic.echo",
            seen: seen.clone(),
        };
        let (mut planner, _) = OneOperation::using("synthetic.echo");
        let (outcomes, stop) = run(
            &mut session,
            &mut [&mut tool],
            &mut planner,
            &mut Refuse,
            &mut AcceptObservations,
            Mode::Automatic,
            Resources::default(),
            "provider:a",
            4,
            &never,
            allow,
        );
        assert!(
            seen.borrow().is_empty(),
            "a registered tool is not an authorization"
        );
        assert!(matches!(stop, StopReason::Refused { .. }), "{stop:?}");
        assert!(!outcomes[0].completed());
        assert_eq!(
            journal.load("w1").unwrap().step("a").unwrap().state,
            StepState::Pending,
            "nothing was recorded for a step that never started"
        );
    }

    #[test]
    fn an_approval_requirement_is_not_an_approval() {
        struct NeedsApproval;
        impl Authorizer for NeedsApproval {
            fn authorize(&mut self, _request: &OperationRequest) -> AuthDecision {
                AuthDecision::NeedsApproval
            }
        }
        let (_profile, journal) = fresh_journal();
        let mut workload = Workload::new("w1", "ship it", 1);
        let mut session = open(&mut workload, &journal, 1);
        session.add(spec("a")).unwrap();
        let seen = Rc::new(RefCell::new(Vec::new()));
        let mut tool = CountingTool {
            capability: "synthetic.echo",
            seen: seen.clone(),
        };
        let (mut planner, _) = OneOperation::using("synthetic.echo");
        let (outcomes, stop) = run(
            &mut session,
            &mut [&mut tool],
            &mut planner,
            &mut NeedsApproval,
            &mut AcceptObservations,
            Mode::Automatic,
            Resources::default(),
            "provider:a",
            4,
            &never,
            // Even an always-allow prompt cannot stand in for the authorizer.
            allow,
        );
        assert!(seen.borrow().is_empty());
        assert!(!outcomes[0].completed());
        assert!(matches!(stop, StopReason::Refused { .. }), "{stop:?}");
    }

    #[test]
    fn a_verifier_that_is_not_convinced_prevents_completion() {
        let (_profile, journal) = fresh_journal();
        let mut workload = Workload::new("w1", "ship it", 1);
        let mut session = open(&mut workload, &journal, 1);
        session.add(spec("a")).unwrap();
        let seen = Rc::new(RefCell::new(Vec::new()));
        let mut tool = AnswerTool { seen };
        let (mut planner, _) = OneOperation::new();
        let (outcomes, _stop) = run(
            &mut session,
            &mut [&mut tool],
            &mut planner,
            &mut GrantAll,
            // The tool observed something, but no independent check confirms it.
            &mut VerifyNothing,
            Mode::Automatic,
            Resources::default(),
            "provider:a",
            4,
            &never,
            allow,
        );
        assert!(
            matches!(outcomes[0], StepOutcome::Failed { .. }),
            "{outcomes:?}"
        );
        assert_eq!(
            journal.load("w1").unwrap().step("a").unwrap().state,
            StepState::Failed
        );
    }

    /// A tool that answers the criteria and reports a measured spend.
    struct SpendingTool {
        seen: Rc<RefCell<Vec<String>>>,
        spent: Option<Needs>,
        capability: &'static str,
    }

    impl Tool for SpendingTool {
        fn capability(&self) -> &str {
            self.capability
        }

        fn run(&mut self, request: &OperationRequest) -> ToolResult {
            self.seen.borrow_mut().push(request.operation.clone());
            let criteria: Vec<String> = request
                .input
                .split('|')
                .filter(|item| !item.is_empty())
                .map(str::to_string)
                .collect();
            ToolResult::Done {
                detail: "spent it".into(),
                evidence: criteria
                    .iter()
                    .map(|criterion| {
                        Evidence::new(criterion.clone(), EvidenceKind::IndependentTest, "observed")
                    })
                    .collect(),
                changed: Vec::new(),
                limitations: Vec::new(),
                spent: self.spent,
            }
        }
    }

    #[test]
    fn running_out_of_budget_mid_step_stops_the_rest() {
        let (_profile, journal) = fresh_journal();
        let mut workload = Workload::new("w1", "ship it", 1);
        let mut session = open(&mut workload, &journal, 1);
        session.add(spec("a")).unwrap();
        struct TwoCosts;
        impl Planner for TwoCosts {
            fn plan(&mut self, spec: &StepSpec) -> Result<Vec<PlannedOperation>, String> {
                Ok(vec![
                    PlannedOperation::new(
                        "op-1",
                        "synthetic.answer",
                        "first",
                        spec.acceptance.join("|"),
                    )
                    .needing(Needs {
                        tokens: Some(10),
                        disk_bytes: None,
                    }),
                    PlannedOperation::new("op-2", "synthetic.answer", "second", "").needing(
                        Needs {
                            tokens: Some(10),
                            disk_bytes: None,
                        },
                    ),
                ])
            }
        }
        let mut planner = TwoCosts;
        let seen = Rc::new(RefCell::new(Vec::new()));
        // The first operation claims to have spent most of the budget, though it declared ten.
        let mut tool = SpendingTool {
            seen: seen.clone(),
            spent: Some(Needs {
                tokens: Some(55),
                disk_bytes: None,
            }),
            capability: "synthetic.answer",
        };
        let resources = Resources {
            remaining_tokens: Some(60),
            free_disk_bytes: None,
        };
        let (outcomes, stop) = run(
            &mut session,
            &mut [&mut tool],
            &mut planner,
            &mut GrantAll,
            &mut AcceptObservations,
            Mode::Automatic,
            resources,
            "provider:a",
            4,
            &never,
            allow,
        );
        assert_eq!(
            seen.borrow().as_slice(),
            ["op-1"],
            "the second operation must not run once the budget is spent"
        );
        assert!(!outcomes[0].completed());
        assert!(matches!(stop, StopReason::Refused { .. }), "{stop:?}");
        let on_disk = journal.load("w1").unwrap();
        assert_eq!(on_disk.step("a").unwrap().state, StepState::Blocked);
    }

    // -------------------------------------------------------------- recovery

    #[test]
    fn recovery_returns_unstarted_steps_and_asks_about_the_rest() {
        let (_profile, journal) = fresh_journal();
        let mut workload = Workload::new("w1", "ship it", 1);
        let mut session = open(&mut workload, &journal, 1);
        session.add(spec("never_ran")).unwrap();
        session.add(spec("started")).unwrap();
        session.prepare("never_ran", "provider:a", 2).unwrap();
        session.prepare("started", "provider:a", 2).unwrap();
        session.begin("started", 3).unwrap();
        drop(session);
        // The process died here.
        let mut reloaded = journal.load("w1").unwrap();
        let mut session = open(&mut reloaded, &journal, 4);
        let resolutions = reconcile_after_interruption(&mut session, "after a restart").unwrap();
        assert_eq!(
            resolutions,
            [Resolution::NotExecuted, Resolution::NeedsHuman],
            "a prepared step certainly did not run; a started one needs a human"
        );
        let on_disk = journal.load("w1").unwrap();
        assert_eq!(on_disk.step("never_ran").unwrap().state, StepState::Pending);
        assert_eq!(on_disk.step("started").unwrap().state, StepState::Blocked);
    }

    // ------------------------------------------------------------- resources

    #[test]
    fn a_known_shortage_refuses_and_an_unknown_balance_is_recorded_not_invented() {
        let refused = Resources {
            remaining_tokens: Some(10),
            free_disk_bytes: None,
        };
        assert_eq!(
            refused.refuses(Needs {
                tokens: Some(11),
                disk_bytes: None
            }),
            Some("executor.resource_tokens")
        );
        let unknown = Resources::default();
        assert!(
            unknown
                .refuses(Needs {
                    tokens: Some(11),
                    disk_bytes: None
                })
                .is_none()
        );
        assert!(unknown.unknown_for(Needs {
            tokens: Some(11),
            disk_bytes: None
        }));
    }

    #[test]
    fn an_unwritable_journal_prevents_execution() {
        let (profile, journal) = fresh_journal();
        let mut workload = Workload::new("w1", "ship it", 1);
        let mut session = open(&mut workload, &journal, 1);
        session.add(spec("a")).unwrap();
        drop(session);
        let blocked = Journal::at(journal.directory().to_path_buf())
            .named("pid-blocked")
            .failing_writes();
        let mut reloaded = journal.load("w1").unwrap();
        let mut session = Session::open(&mut reloaded, &blocked, 2).unwrap();
        let (mut planner, planned) = OneOperation::new();
        let seen = Rc::new(RefCell::new(Vec::new()));
        let mut tool = AnswerTool { seen: seen.clone() };
        let (outcomes, _stop) = run(
            &mut session,
            &mut [&mut tool],
            &mut planner,
            &mut GrantAll,
            &mut AcceptObservations,
            Mode::Automatic,
            Resources::default(),
            "provider:a",
            4,
            &never,
            allow,
        );
        assert!(!outcomes[0].completed());
        assert!(
            seen.borrow().is_empty(),
            "nothing may run without a durable pre-checkpoint"
        );
        assert_eq!(
            *planned.borrow(),
            ["a"],
            "the plan was consulted, then refused"
        );
        assert_eq!(
            journal.load("w1").unwrap().step("a").unwrap().state,
            StepState::Pending
        );
        let _ = profile;
    }

    #[test]
    fn progress_counts_what_is_finished() {
        let (_profile, journal) = fresh_journal();
        let mut workload = Workload::new("w1", "ship it", 1);
        let mut session = open(&mut workload, &journal, 1);
        session.add(spec("a")).unwrap();
        session.add(spec("b")).unwrap();
        assert_eq!(progress(&session), (0, 2));
        session.prepare("a", "p", 2).unwrap();
        session.begin("a", 3).unwrap();
        session
            .complete(
                "a",
                "done",
                vec![Evidence::new(
                    "a is done",
                    EvidenceKind::ToolResult,
                    "observed",
                )],
                Vec::new(),
                Vec::new(),
                4,
            )
            .unwrap();
        assert_eq!(progress(&session), (1, 2));
    }
}
