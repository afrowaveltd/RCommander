//! Turning a routed model into the executor's two advisory roles (Phase 25.11.3, priority A1).
//!
//! The durable executor already decides *whether* work may run: authorization, resources,
//! checkpoints, verification and completion are all in `rc_core::executor` and none of them is
//! reimplemented here. What it does not do is decide *what* a step intends, because that is a
//! judgement a model may make. This module supplies exactly that judgement and nothing else:
//!
//! * [`ModelPlanner`] answers `Planner::plan` for one step by asking the routed model for a bounded
//!   list of operations. It dispatches through [`crate::dispatch::Dispatcher`], so every planning
//!   request is admitted against the owner's catalogue, reserved in the durable ledger, sent
//!   through the owner's transport and reconciled against reported usage exactly like a chat
//!   request.
//! * [`ModelPlanner::plan_steps`] answers the earlier question — which steps this workload has — so
//!   a workload whose objective the owner approved can get a plan without a second execution
//!   engine or a second store: the steps are recorded through the same journal the executor uses.
//!
//! Three rules are structural rather than aspirational.
//!
//! **The model proposes capabilities from a closed vocabulary.** [`Offering`] is what this
//! application can actually prove, and a plan naming anything else is refused rather than
//! approximated, so a model cannot invent a capability by naming one.
//!
//! **An external effect is never inferred.** An operation that declares itself externally
//! consequential is refused unless the run was explicitly authorized for external effects, because
//! the approval that would make it safe is not something a plan may grant itself.
//!
//! **A model's answer is data, not authority.** Nothing here grants a permission, widens a scope or
//! turns a claim into evidence: the produced operations still pass the executor's authorizer, and
//! the evidence that completes a step still comes from a tool.

use crate::dispatch::{Backend, DispatchOutcome, DispatchRequest, Dispatcher};
use rc_core::context::{EstimatedCounter, TokenCounter};
use rc_core::executor::{PlannedOperation, Planner};
use rc_core::model_catalog::ModelCatalog;
use rc_core::quota::QuotaLedger;
use rc_core::workload::StepSpec;
use rc_llm::Message;
use serde::Deserialize;
use std::sync::{Arc, Mutex};

/// The largest answer this module will read.
///
/// A plan is a handful of operations, not a document. Anything longer is refused rather than
/// truncated into a plan the model did not write.
pub const MAX_REPLY_BYTES: usize = 16_384;

/// How many operations one step may intend.
pub const MAX_OPERATIONS: usize = 12;

/// How many steps one workload plan may declare.
pub const MAX_STEPS: usize = 24;

/// The longest identifier or text field this module will accept.
const MAX_FIELD_CHARS: usize = 2_048;

/// One capability this application can offer a plan, and what it proves.
///
/// The criterion is the evidence name the tool actually records, so a step's acceptance criterion
/// and the evidence that completes it are the same string by construction rather than by luck.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Offering {
    /// The capability name a plan must use.
    pub capability: String,
    /// The acceptance criteria this capability can prove, verbatim as the tool records them.
    pub criteria: Vec<String>,
    /// What it does and what input it expects, in the words the model is shown.
    pub description: String,
}

impl Offering {
    /// One offering that proves one criterion.
    pub fn new(
        capability: impl Into<String>,
        criterion: impl Into<String>,
        description: impl Into<String>,
    ) -> Self {
        Self {
            capability: capability.into(),
            criteria: vec![criterion.into()],
            description: description.into(),
        }
    }

    /// One offering that proves several criteria, such as a measurement and a count.
    pub fn proving(
        capability: impl Into<String>,
        criteria: &[&str],
        description: impl Into<String>,
    ) -> Self {
        Self {
            capability: capability.into(),
            criteria: criteria.iter().map(|item| (*item).to_string()).collect(),
            description: description.into(),
        }
    }

    /// True when this offering proves `criterion`.
    fn proves(&self, criterion: &str) -> bool {
        self.criteria.iter().any(|known| known == criterion)
    }
}

/// Why a model's answer could not become a plan.
///
/// Every reason is bounded and free of credentials, and it carries at most a short preview of the
/// reply, so it is safe to show, to record and to log.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PlanError {
    /// The reply was larger than [`MAX_REPLY_BYTES`].
    TooLarge(usize),
    /// The reply held no JSON at all.
    NotJson(String),
    /// The JSON was there but did not describe a plan.
    Malformed(String),
    /// The plan asked for more work than one step may intend.
    TooMany(usize),
    /// The plan named a capability this application does not offer.
    UnknownCapability(String),
    /// The plan declared an externally consequential operation without authority for one.
    ExternalEffectRefused(String),
    /// A step's acceptance criterion is one this application cannot prove.
    UnprovableCriterion(String),
    /// The plan named no operation or no step at all, so there is nothing to run.
    Empty,
}

impl PlanError {
    /// A bounded, non-secret reason safe to show and to record.
    pub fn reason(&self) -> String {
        match self {
            PlanError::TooLarge(bytes) => {
                format!("workload.plan.too_large: {bytes} > {MAX_REPLY_BYTES}")
            }
            PlanError::NotJson(detail) => format!("workload.plan.not_json: {detail}"),
            PlanError::Malformed(detail) => format!("workload.plan.malformed: {detail}"),
            PlanError::TooMany(count) => format!("workload.plan.too_many: {count}"),
            PlanError::UnknownCapability(name) => {
                format!("workload.plan.unknown_capability: {name}")
            }
            PlanError::ExternalEffectRefused(name) => {
                format!("workload.plan.external_effect_refused: {name}")
            }
            PlanError::UnprovableCriterion(name) => {
                format!("workload.plan.unprovable_criterion: {name}")
            }
            PlanError::Empty => "workload.plan.empty".to_string(),
        }
    }
}

impl std::fmt::Display for PlanError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}", self.reason())
    }
}

impl std::error::Error for PlanError {}

/// What a provider said when it could not serve a planning request.
///
/// Kept apart from the human-readable reason because the run loop acts on the distinction: a
/// provider that stopped answering is a capacity suspension, while a provider that said "wait" is
/// a different fact and is never reported as the same one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Signal {
    /// Nothing unplanned happened.
    None,
    /// The provider asked for a delay it announced.
    RateLimited { until: i64 },
    /// The provider did not answer, or the transport to it failed.
    Unavailable { reason: String },
}

impl Signal {
    /// True when the provider, rather than this application, is why the request did not happen.
    pub fn is_provider_side(&self) -> bool {
        !matches!(self, Signal::None)
    }
}

/// What one run asked the models for, for the status surface and the audit trail.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Usage {
    /// Requests this planner dispatched.
    pub requests: u64,
    /// Tokens the durable ledger booked for those requests.
    pub charged_tokens: u64,
    /// The connection that answered most recently, as the receipt named it.
    pub last_connection: Option<String>,
    /// The catalogue model that answered most recently.
    pub last_model: Option<String>,
}

/// A planner and stepper backed by the owner's routed model.
///
/// The planner owns no transport of its own: [`crate::dispatch::Dispatcher`] is the one path, and
/// the backend is a parameter so the whole thing is testable without a socket.
pub struct ModelPlanner<B: Backend> {
    dispatcher: Dispatcher<B>,
    catalogue: ModelCatalog,
    ledger: Arc<Mutex<QuotaLedger>>,
    model_id: String,
    workload: String,
    objective: String,
    allow_remote: bool,
    allow_external_effects: bool,
    offerings: Vec<Offering>,
    max_output_tokens: u64,
    counter: EstimatedCounter,
    clock: Box<dyn Fn() -> i64 + Send>,
    sequence: u64,
    usage: Usage,
    signal: Signal,
    /// The plan most recently produced, shared with the approval bridge.
    ///
    /// The executor asks the planner for a step's operations and *then* asks the application whether
    /// they may run, so the application has to be able to describe exactly what was planned. A cell
    /// is used rather than a borrow because the two questions arrive through different seams.
    last: Arc<Mutex<Option<Vec<PlannedOperation>>>>,
}

impl<B: Backend> ModelPlanner<B> {
    /// A planner for `model_id`, offering exactly `offerings`.
    ///
    /// The ledger is shared rather than copied so the run loop and the planner book into the same
    /// durable record: two ledgers would be two budgets.
    pub fn new(
        backend: B,
        catalogue: ModelCatalog,
        ledger: Arc<Mutex<QuotaLedger>>,
        model_id: impl Into<String>,
        offerings: Vec<Offering>,
    ) -> Self {
        Self {
            dispatcher: Dispatcher::new(backend),
            catalogue,
            ledger,
            model_id: model_id.into(),
            workload: String::new(),
            objective: String::new(),
            allow_remote: false,
            allow_external_effects: false,
            offerings,
            max_output_tokens: crate::dispatch::DEFAULT_MAX_OUTPUT_TOKENS,
            counter: EstimatedCounter,
            clock: Box::new(|| 0),
            sequence: 0,
            usage: Usage::default(),
            signal: Signal::None,
            last: Arc::new(Mutex::new(None)),
        }
    }

    /// The workload this planner is planning for, which the prompt states.
    pub fn for_workload(mut self, id: impl Into<String>, objective: impl Into<String>) -> Self {
        self.workload = id.into();
        self.objective = objective.into();
        self
    }

    /// Whether a request's data may leave this machine. Off until the owner's setting says so.
    pub fn allowing_remote(mut self, allow: bool) -> Self {
        self.allow_remote = allow;
        self
    }

    /// Whether a plan may declare externally consequential operations.
    pub fn allowing_external_effects(mut self, allow: bool) -> Self {
        self.allow_external_effects = allow;
        self
    }

    /// The answer reserve for one planning request.
    pub fn with_output_reserve(mut self, tokens: u64) -> Self {
        self.max_output_tokens = tokens.max(1);
        self
    }

    /// The clock the dispatch records its reservation against.
    pub fn with_clock(mut self, clock: impl Fn() -> i64 + Send + 'static) -> Self {
        self.clock = Box::new(clock);
        self
    }

    /// Point the planner at a different catalogue model, as a handover requires.
    pub fn set_model(&mut self, model_id: impl Into<String>) {
        self.model_id = model_id.into();
    }

    /// Point the planner at different wording, as an assignment review requires.
    ///
    /// The plan is asked for against the assignment the owner is being offered, so the steps answer
    /// the wording that would be agreed rather than the wording that was rejected.
    pub fn set_objective(&mut self, objective: impl Into<String>) {
        self.objective = objective.into();
    }

    /// The catalogue model currently planned with.
    pub fn model_id(&self) -> &str {
        &self.model_id
    }

    /// What the models were asked for so far.
    pub fn usage(&self) -> &Usage {
        &self.usage
    }

    /// What the provider last said when it could not serve a request.
    pub fn signal(&self) -> &Signal {
        &self.signal
    }

    /// The vocabularity this planner will accept a plan from.
    pub fn offerings(&self) -> &[Offering] {
        &self.offerings
    }

    /// A handle on the plan most recently produced.
    ///
    /// The approval bridge reads it to ask the owner about the exact operations the executor is
    /// about to run, rather than about what the application guessed they might be.
    pub fn last_plan_handle(&self) -> std::sync::Arc<Mutex<Option<Vec<PlannedOperation>>>> {
        self.last.clone()
    }

    /// Ask the model for the steps of this workload.
    ///
    /// A step's acceptance criterion is chosen from the closed vocabulary, so a step the model
    /// invents cannot be one whose completion nothing in this application could ever prove.
    pub fn plan_steps(&mut self) -> Result<Vec<StepSpec>, String> {
        let prompt = steps_prompt(&self.workload, &self.objective, &self.offerings, MAX_STEPS);
        let reply = self.ask("steps", &prompt)?;
        parse_steps(&reply, &self.offerings, MAX_STEPS).map_err(|error| error.reason())
    }

    /// Dispatch one planning request through the admitted, ledger-backed path.
    fn ask(&mut self, task: &str, prompt: &str) -> Result<String, String> {
        self.sequence = self.sequence.saturating_add(1);
        let request_id = format!("workload-{}-{task}-{}", key(&self.workload), self.sequence);
        let prompt_tokens = self.counter.count(prompt);
        let mut request = DispatchRequest::new(
            request_id,
            self.model_id.clone(),
            vec![Message::user(prompt)],
            prompt_tokens,
            self.max_output_tokens,
        );
        request.allow_remote = self.allow_remote;
        let now = (self.clock)();
        // Admit and reserve under the ledger, then let it go: the provider call below can take
        // minutes, and the configuration window reads the same ledger.
        let admitted = match self.ledger.lock() {
            Ok(mut ledger) => self
                .dispatcher
                .admit(&self.catalogue, &mut ledger, &request, now),
            Err(_) => {
                self.signal = Signal::Unavailable {
                    reason: "workload.plan.ledger_poisoned".into(),
                };
                return Err(self.signal_reason());
            }
        };
        let outcome = match admitted {
            Ok(admitted) => {
                let executed = self.dispatcher.execute(&admitted, &mut |resolved, chat| {
                    self.dispatcher.backend().chat(resolved, chat)
                });
                match self.ledger.lock() {
                    Ok(mut ledger) => self.dispatcher.settle(&mut ledger, admitted, executed),
                    Err(_) => {
                        self.signal = Signal::Unavailable {
                            reason: "workload.plan.ledger_poisoned".into(),
                        };
                        return Err(self.signal_reason());
                    }
                }
            }
            Err(refused) => *refused,
        };
        self.usage.requests = self.usage.requests.saturating_add(1);
        match outcome {
            DispatchOutcome::Answered { reply, receipt } => {
                self.signal = Signal::None;
                self.usage.charged_tokens = self
                    .usage
                    .charged_tokens
                    .saturating_add(receipt.charged.unwrap_or(0));
                self.usage.last_connection = Some(receipt.connection_id);
                self.usage.last_model = Some(receipt.model_id);
                Ok(reply.content)
            }
            DispatchOutcome::RateLimited { until, .. } => {
                // A provider that says "wait" is a provider-side fact, and the delay it announced
                // is what is recorded: nothing is inferred about its remaining allowance.
                self.signal = Signal::RateLimited { until };
                Err(self.signal_reason())
            }
            DispatchOutcome::Failed {
                error, transport, ..
            } => {
                // A transport kind is a bounded label; a provider's own message is text and is
                // bounded too, so a busy provider cannot fill the journal with its prose.
                self.signal = Signal::Unavailable {
                    reason: transport
                        .map(|kind| format!("transport: {kind:?}"))
                        .unwrap_or_else(|| bound(&error, 200)),
                };
                Err(self.signal_reason())
            }
            DispatchOutcome::Refused { refusal } => {
                self.signal = Signal::None;
                Err(format!("workload.plan.refused: {refusal:?}"))
            }
            DispatchOutcome::Unresolvable { error } => {
                self.signal = Signal::None;
                Err(format!("workload.plan.unresolvable: {error}"))
            }
            DispatchOutcome::InvalidGeneration { error } => {
                self.signal = Signal::None;
                Err(format!("workload.plan.invalid_generation: {error}"))
            }
            DispatchOutcome::NotReserved { error } => {
                self.signal = Signal::None;
                Err(format!("workload.plan.not_reserved: {error}"))
            }
            DispatchOutcome::NotPersisted { error } => {
                self.signal = Signal::None;
                Err(format!(
                    "workload.plan.not_persisted: {}",
                    bound(&error, 200)
                ))
            }
        }
    }

    /// The reason matching the current signal, so the caller records one consistent sentence.
    fn signal_reason(&self) -> String {
        match &self.signal {
            Signal::None => "workload.plan.failed".to_string(),
            Signal::RateLimited { until } => {
                format!("workload.plan.rate_limited: retry after {until}")
            }
            Signal::Unavailable { reason } => {
                format!("workload.plan.unavailable: {reason}")
            }
        }
    }
}

impl<B: Backend> Planner for ModelPlanner<B> {
    fn plan(&mut self, spec: &StepSpec) -> Result<Vec<PlannedOperation>, String> {
        let prompt = operations_prompt(
            &self.workload,
            &self.objective,
            spec,
            &self.offerings,
            MAX_OPERATIONS,
        );
        let reply = self.ask("operations", &prompt)?;
        let operations = parse_operations(
            &reply,
            &self.offerings,
            self.allow_external_effects,
            MAX_OPERATIONS,
        )
        .map_err(|error| error.reason())?;
        if let Ok(mut last) = self.last.lock() {
            *last = Some(operations.clone());
        }
        Ok(operations)
    }
}

/// The prompt that asks for one step's operations.
///
/// It states the closed vocabulary, the input syntax, the bound and the prohibitions. The prompt is
/// a convenience: the guard is [`parse_operations`], which refuses anything the prompt forbade.
pub fn operations_prompt(
    workload: &str,
    objective: &str,
    spec: &StepSpec,
    offerings: &[Offering],
    max_operations: usize,
) -> String {
    let mut text = String::with_capacity(1_024);
    text.push_str(
        "You plan ONE step of a durable workload. Answer with ONE JSON object and nothing else:\n\
         {\"operations\": [{\"id\": string, \"capability\": string, \"intent\": string,\n\
          \"input\": string, \"external_effect\": false}]}\n\n\
         Rules you must follow:\n\
         - Use only the capabilities listed below. Any other capability is refused.\n\
         - Use between 1 and ",
    );
    text.push_str(&max_operations.to_string());
    text.push_str(
        " operations. Prefer the fewest operations that actually answer the step.\n\
         - `input` is a key=value list, one pair per line, using only the keys the capability\n\
           description names. Do not invent keys.\n\
         - Every capability listed here is read-only; never declare an external effect.\n\
         - Do not describe work for other steps. Do not add work outside this step.\n\n\
         Capabilities:\n",
    );
    for offering in offerings {
        text.push_str(&format!(
            "- {}: {}\n",
            offering.capability,
            bound(&offering.description, MAX_FIELD_CHARS)
        ));
    }
    text.push_str(&format!("\nWorkload: {}\n", bound(workload, 200)));
    text.push_str(&format!("Objective: {}\n", bound(objective, 500)));
    text.push_str(&format!("Step: {}\n", bound(&spec.id, 120)));
    text.push_str(&format!(
        "What the step is for: {}\n",
        bound(&spec.objective, 500)
    ));
    text.push_str("This step is complete when evidence of:\n");
    for criterion in &spec.acceptance {
        text.push_str(&format!("- {}\n", bound(criterion, 200)));
    }
    text
}

/// The prompt that asks for a workload's steps.
pub fn steps_prompt(
    workload: &str,
    objective: &str,
    offerings: &[Offering],
    max_steps: usize,
) -> String {
    let mut text = String::with_capacity(1_024);
    text.push_str(
        "You plan the steps of one durable workload. Answer with ONE JSON object and nothing else:\n\
         {\"steps\": [{\"id\": string, \"objective\": string, \"acceptance\": [string]}]}\n\n\
         Rules you must follow:\n\
         - Use between 1 and ",
    );
    text.push_str(&max_steps.to_string());
    text.push_str(
        " steps. Prefer the fewest steps that make the objective checkable.\n\
         - An `id` is short, lowercase, and made of letters, digits, '-' or '_'.\n\
         - Each step's `acceptance` must list only the criteria below, because those are the\n\
           only facts this application can actually prove. Never invent a criterion.\n\
         - Steps are done in the order you list them. Do not restate the same work twice.\n\
         - Never propose work whose effect this application cannot verify.\n\n\
         Capabilities and the criteria they prove:\n",
    );
    for offering in offerings {
        text.push_str(&format!(
            "- {}: proves {} — {}\n",
            offering.capability,
            offering.criteria.join(", "),
            bound(&offering.description, MAX_FIELD_CHARS)
        ));
    }
    text.push_str(&format!("\nWorkload: {}\n", bound(workload, 200)));
    text.push_str(&format!("Objective: {}\n", bound(objective, 1_000)));
    text
}

#[derive(Deserialize)]
struct RawOperations {
    #[serde(default)]
    operations: Vec<RawOperation>,
}

#[derive(Deserialize)]
struct RawOperation {
    #[serde(default)]
    id: String,
    #[serde(default)]
    capability: String,
    #[serde(default)]
    intent: String,
    #[serde(default)]
    input: String,
    #[serde(default)]
    external_effect: bool,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum RawOperationsReply {
    Named(RawOperations),
    Bare(Vec<RawOperation>),
}

impl RawOperationsReply {
    fn into_operations(self) -> Vec<RawOperation> {
        match self {
            RawOperationsReply::Named(named) => named.operations,
            RawOperationsReply::Bare(list) => list,
        }
    }
}

/// Read a model's reply as the operations one step intends.
pub fn parse_operations(
    reply: &str,
    offerings: &[Offering],
    allow_external_effects: bool,
    max_operations: usize,
) -> Result<Vec<PlannedOperation>, PlanError> {
    let json = json_span(reply).ok_or_else(|| PlanError::NotJson(preview(reply)))?;
    if json.len() > MAX_REPLY_BYTES {
        return Err(PlanError::TooLarge(json.len()));
    }
    let parsed: RawOperationsReply = serde_json::from_str(json)
        .map_err(|error| PlanError::Malformed(bound(&error.to_string(), 200)))?;
    let raw = parsed.into_operations();
    if raw.is_empty() {
        return Err(PlanError::Empty);
    }
    if raw.len() > max_operations {
        return Err(PlanError::TooMany(raw.len()));
    }
    let mut operations: Vec<PlannedOperation> = Vec::with_capacity(raw.len());
    for (index, item) in raw.into_iter().enumerate() {
        let capability = bound(item.capability.trim(), 120);
        if !offerings
            .iter()
            .any(|offering| offering.capability == capability)
        {
            return Err(PlanError::UnknownCapability(capability));
        }
        if item.external_effect && !allow_external_effects {
            return Err(PlanError::ExternalEffectRefused(capability));
        }
        let intent = bound(item.intent.trim(), MAX_FIELD_CHARS);
        if intent.is_empty() {
            return Err(PlanError::Malformed(format!(
                "operation {index}: no intent"
            )));
        }
        let id = match sanitize_id(&item.id) {
            Some(id) => id,
            None => format!("op-{}", index + 1),
        };
        if operations.iter().any(|known| known.id == id) {
            return Err(PlanError::Malformed(format!(
                "operation {id} declared twice"
            )));
        }
        let mut operation = PlannedOperation::new(
            id,
            capability.clone(),
            intent,
            bound(&item.input, MAX_FIELD_CHARS),
        );
        if item.external_effect {
            operation = operation.external();
        }
        operations.push(operation);
    }
    Ok(operations)
}

#[derive(Deserialize)]
struct RawSteps {
    #[serde(default)]
    steps: Vec<RawStep>,
}

#[derive(Deserialize)]
struct RawStep {
    #[serde(default)]
    id: String,
    #[serde(default)]
    objective: String,
    #[serde(default)]
    acceptance: Vec<String>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum RawStepsReply {
    Named(RawSteps),
    Bare(Vec<RawStep>),
}

impl RawStepsReply {
    fn into_steps(self) -> Vec<RawStep> {
        match self {
            RawStepsReply::Named(named) => named.steps,
            RawStepsReply::Bare(list) => list,
        }
    }
}

/// Read a model's reply as the steps of one workload.
///
/// A criterion this application cannot prove is refused rather than accepted: a step whose
/// completion nothing can establish would block the workload forever, and telling the owner that
/// now is better than discovering it after the work ran.
pub fn parse_steps(
    reply: &str,
    offerings: &[Offering],
    max_steps: usize,
) -> Result<Vec<StepSpec>, PlanError> {
    let json = json_span(reply).ok_or_else(|| PlanError::NotJson(preview(reply)))?;
    if json.len() > MAX_REPLY_BYTES {
        return Err(PlanError::TooLarge(json.len()));
    }
    let parsed: RawStepsReply = serde_json::from_str(json)
        .map_err(|error| PlanError::Malformed(bound(&error.to_string(), 200)))?;
    let raw = parsed.into_steps();
    if raw.is_empty() {
        return Err(PlanError::Empty);
    }
    if raw.len() > max_steps {
        return Err(PlanError::TooMany(raw.len()));
    }
    let mut steps: Vec<StepSpec> = Vec::with_capacity(raw.len());
    for (index, item) in raw.into_iter().enumerate() {
        let objective = bound(item.objective.trim(), 500);
        if objective.is_empty() {
            return Err(PlanError::Malformed(format!("step {index}: no objective")));
        }
        let id = sanitize_id(&item.id).unwrap_or_else(|| format!("step-{}", index + 1));
        if steps.iter().any(|known| known.id == id) {
            return Err(PlanError::Malformed(format!("step {id} declared twice")));
        }
        if item.acceptance.is_empty() {
            return Err(PlanError::Malformed(format!("step {id}: no acceptance")));
        }
        let mut spec = StepSpec::new(id.clone(), objective);
        for criterion in item.acceptance {
            let criterion = bound(criterion.trim(), 200);
            if !offerings.iter().any(|offering| offering.proves(&criterion)) {
                return Err(PlanError::UnprovableCriterion(criterion));
            }
            spec = spec.accepting(criterion);
        }
        steps.push(spec);
    }
    Ok(steps)
}

/// The first balanced JSON value in the text, if there is one.
///
/// A model often wraps its answer in prose or a fenced block. The outermost object or array is
/// taken as the answer; anything else is refused rather than searched for optimistically.
fn json_span(text: &str) -> Option<&str> {
    let trimmed = text.trim();
    let start = trimmed.find(['{', '['])?;
    let opener = trimmed.as_bytes()[start];
    let closer = if opener == b'{' { b'}' } else { b']' };
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    for (offset, byte) in trimmed.as_bytes()[start..].iter().enumerate() {
        let byte = *byte;
        if in_string {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                in_string = false;
            }
            continue;
        }
        match byte {
            b'"' => in_string = true,
            value if value == opener => depth += 1,
            value if value == closer => {
                depth -= 1;
                if depth == 0 {
                    return Some(&trimmed[start..start + offset + 1]);
                }
            }
            _ => {}
        }
    }
    None
}

/// A step or operation identifier this journal will accept.
fn sanitize_id(raw: &str) -> Option<String> {
    let cleaned: String = raw
        .trim()
        .chars()
        .filter(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.')
        })
        .take(64)
        .collect::<String>()
        .to_ascii_lowercase();
    (!cleaned.is_empty()).then_some(cleaned)
}

/// A workload id as it may appear inside a request id.
fn key(id: &str) -> String {
    sanitize_id(id).unwrap_or_else(|| "workload".to_string())
}

/// Trim text to `limit` characters, without splitting a character.
fn bound(text: &str, limit: usize) -> String {
    text.chars()
        .filter(|character| !character.is_control() || *character == '\n')
        .take(limit)
        .collect::<String>()
        .trim()
        .to_string()
}

/// A short, non-secret preview of a reply, for a refusal reason.
fn preview(text: &str) -> String {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return "empty".to_string();
    }
    bound(trimmed, 120)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rc_core::model_catalog::{
        Capability, ModelProfile, QuotaPeriod, QuotaWindow, RoutingPreference, TokenQuota,
    };
    use rc_core::providers::{ProviderConnection, ProviderKind, ResolvedModel};
    use rc_llm::{ChatReply, ChatRequest, LlmError};
    use std::collections::VecDeque;

    /// 2026-11-27T12:00:00Z, so nothing depends on the wall clock.
    const NOON: i64 = 1_795_780_800;

    /// What this application can prove, in the vocabulary a plan must use.
    fn offerings() -> Vec<Offering> {
        vec![
            Offering::new(
                "runtime.system",
                "runtime.system",
                "reports the host operating system and which tooling is present; input: none",
            ),
            Offering::proving(
                "runtime.inventory",
                &["runtime.inventory", "directory.measured"],
                "measures one directory; input: path=<dir>, optional depth=<1-8>, entries=<1-5000>",
            ),
            Offering::new(
                "runtime.inspect",
                "original.text",
                "reads one file through the guarded reader; input: path=<file>",
            ),
        ]
    }

    fn catalogue() -> ModelCatalog {
        ModelCatalog {
            connections: vec![ProviderConnection {
                id: "default".into(),
                kind: ProviderKind::Ollama,
                base_url: "http://127.0.0.1:11434".into(),
                executable: None,
                models_dir: None,
                startup: None,
                account: None,
                quota_group: None,
                account_group: None,
                enabled: true,
            }],
            quotas: vec![TokenQuota {
                id: "pool".into(),
                tokens: 1_000_000,
                period: QuotaPeriod::Hour,
                window: QuotaWindow::Rolling,
            }],
            models: vec![ModelProfile {
                id: "tiny".into(),
                connection_id: "default".into(),
                model_id: "tiny:1b".into(),
                enabled: true,
                local: true,
                context_tokens: Some(8_192),
                capabilities: [Capability::Text].into_iter().collect(),
                quota_ids: vec!["pool".into()],
                ..ModelProfile::default()
            }],
            routes: vec![RoutingPreference {
                task: "default".into(),
                model_ids: vec!["tiny".into()],
                ..RoutingPreference::default()
            }],
        }
    }

    /// A backend that answers from a script and records every prompt it was sent.
    ///
    /// The prompt log is shared rather than borrowed, so a test can still read what the planner
    /// asked after the planner has taken ownership of the backend.
    #[derive(Clone)]
    struct ScriptedBackend {
        answers: Arc<Mutex<VecDeque<Result<ChatReply, LlmError>>>>,
        prompts: Arc<Mutex<Vec<String>>>,
    }

    impl ScriptedBackend {
        fn answering(contents: &[&str]) -> Self {
            Self {
                answers: Arc::new(Mutex::new(
                    contents
                        .iter()
                        .map(|content| {
                            Ok(ChatReply {
                                content: (*content).to_string(),
                                model: "tiny:1b".into(),
                                done_reason: Some("stop".into()),
                                prompt_tokens: Some(120),
                                answer_tokens: Some(40),
                                tool_calls: Vec::new(),
                                reasoning: None,
                            })
                        })
                        .collect(),
                )),
                prompts: Arc::new(Mutex::new(Vec::new())),
            }
        }

        fn failing(error: LlmError) -> Self {
            Self {
                answers: Arc::new(Mutex::new(VecDeque::from([Err(error)]))),
                prompts: Arc::new(Mutex::new(Vec::new())),
            }
        }

        /// A handle that keeps reporting what this backend was asked, after it is moved.
        fn prompts(&self) -> Arc<Mutex<Vec<String>>> {
            self.prompts.clone()
        }
    }

    impl Backend for ScriptedBackend {
        fn chat(
            &self,
            _resolved: &ResolvedModel,
            request: &ChatRequest,
        ) -> Result<ChatReply, LlmError> {
            self.prompts
                .lock()
                .unwrap()
                .push(request.messages.iter().map(|m| m.content.clone()).collect());
            self.answers
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_else(|| Err(LlmError::new("the script has no answer left")))
        }
    }

    fn ledger(dir: &tempfile::TempDir) -> Arc<Mutex<QuotaLedger>> {
        let ledger = QuotaLedger::load(dir.path().join("quota.toml"), &catalogue().quotas).unwrap();
        Arc::new(Mutex::new(ledger))
    }

    fn planner(
        dir: &tempfile::TempDir,
        backend: ScriptedBackend,
    ) -> (ModelPlanner<ScriptedBackend>, Arc<Mutex<QuotaLedger>>) {
        let ledger = ledger(dir);
        let planner = ModelPlanner::new(backend, catalogue(), ledger.clone(), "tiny", offerings())
            .for_workload("survey", "measure the workspace")
            .with_clock(|| NOON);
        (planner, ledger)
    }

    fn spec() -> StepSpec {
        StepSpec::new("survey", "measure the workspace").accepting("directory.measured")
    }

    #[test]
    fn a_plan_wrapped_in_prose_becomes_operations_the_executor_can_run() {
        // A model that explains itself before answering is normal; the outermost JSON is the plan.
        let reply = "Sure. Here is the plan:\n```json\n{\"operations\": [{\"id\": \"measure\", \
                     \"capability\": \"runtime.inventory\", \"intent\": \"measure the tree\", \
                     \"input\": \"path=/tmp/work\\ndepth=2\"}]}\n```\nThat should be enough.";
        let operations = parse_operations(reply, &offerings(), false, MAX_OPERATIONS).unwrap();
        assert_eq!(operations.len(), 1);
        assert_eq!(operations[0].id, "measure");
        assert_eq!(operations[0].capability, "runtime.inventory");
        assert_eq!(operations[0].intent, "measure the tree");
        assert_eq!(operations[0].input, "path=/tmp/work\ndepth=2");
        assert!(!operations[0].external_effect);
        // A bare array is the same plan, because a model may answer either shape.
        let bare = parse_operations(
            "[{\"capability\": \"runtime.system\", \"intent\": \"look\"}]",
            &offerings(),
            false,
            MAX_OPERATIONS,
        )
        .unwrap();
        assert_eq!(bare.len(), 1);
        assert_eq!(bare[0].capability, "runtime.system");
        // An operation the model did not name still gets a stable, safe identifier.
        assert_eq!(bare[0].id, "op-1");
    }

    #[test]
    fn a_capability_this_application_does_not_offer_is_refused() {
        let reply = "{\"operations\": [{\"id\": \"x\", \"capability\": \"runtime.delete_everything\", \
                     \"intent\": \"remove the tree\", \"input\": \"path=/\"}]}";
        assert_eq!(
            parse_operations(reply, &offerings(), false, MAX_OPERATIONS),
            Err(PlanError::UnknownCapability(
                "runtime.delete_everything".into()
            ))
        );
        // The refusal is a readable reason, and it names what it refused rather than the reply.
        let reason = PlanError::UnknownCapability("runtime.delete_everything".into()).reason();
        assert!(reason.contains("runtime.delete_everything"));
        assert!(reason.starts_with("workload.plan."));
    }

    #[test]
    fn an_external_effect_is_never_granted_by_the_plan_itself() {
        let reply = "{\"operations\": [{\"id\": \"write\", \"capability\": \"runtime.system\", \
                     \"intent\": \"publish\", \"input\": \"\", \"external_effect\": true}]}";
        assert_eq!(
            parse_operations(reply, &offerings(), false, MAX_OPERATIONS),
            Err(PlanError::ExternalEffectRefused("runtime.system".into()))
        );
        // With explicit authority the same plan is read as written, and the flag is kept so the
        // executor can ask before the effect rather than assuming it was approved.
        let operations = parse_operations(reply, &offerings(), true, MAX_OPERATIONS).unwrap();
        assert!(operations[0].external_effect);
    }

    #[test]
    fn an_oversized_answer_is_refused_rather_than_truncated_into_a_plan() {
        let padding = "x".repeat(MAX_REPLY_BYTES + 64);
        let reply = format!(
            "{{\"operations\": [{{\"id\": \"a\", \"capability\": \"runtime.system\", \"intent\": \"{padding}\"}}]}}"
        );
        let refusal = parse_operations(&reply, &offerings(), false, MAX_OPERATIONS).unwrap_err();
        assert!(matches!(refusal, PlanError::TooLarge(_)), "{refusal:?}");
    }

    #[test]
    fn more_operations_than_one_step_may_intend_is_refused() {
        let items: Vec<String> = (0..MAX_OPERATIONS + 1)
            .map(|index| {
                format!(
                    "{{\"id\": \"op{index}\", \"capability\": \"runtime.system\", \"intent\": \"look\"}}"
                )
            })
            .collect();
        let reply = format!("{{\"operations\": [{}]}}", items.join(","));
        assert_eq!(
            parse_operations(&reply, &offerings(), false, MAX_OPERATIONS),
            Err(PlanError::TooMany(MAX_OPERATIONS + 1))
        );
        // An empty plan is refused too: a step with no operation has nothing to authorize, run or
        // verify, so accepting it would record a completion no evidence supports.
        assert_eq!(
            parse_operations("{\"operations\": []}", &offerings(), false, MAX_OPERATIONS),
            Err(PlanError::Empty)
        );
    }

    #[test]
    fn a_plan_that_names_the_same_operation_twice_is_refused() {
        let reply = "{\"operations\": [{\"id\": \"a\", \"capability\": \"runtime.system\", \
                     \"intent\": \"look\"}, {\"id\": \"a\", \"capability\": \"runtime.system\", \
                     \"intent\": \"look again\"}]}";
        let refusal = parse_operations(reply, &offerings(), false, MAX_OPERATIONS).unwrap_err();
        assert!(matches!(refusal, PlanError::Malformed(_)), "{refusal:?}");
        // A reply that is not JSON at all is not a plan, and the refusal says so without quoting
        // anything long.
        let refusal = parse_operations(
            "I cannot help with that.",
            &offerings(),
            false,
            MAX_OPERATIONS,
        )
        .unwrap_err();
        assert!(matches!(refusal, PlanError::NotJson(_)), "{refusal:?}");
    }

    #[test]
    fn a_step_plan_keeps_acceptance_inside_what_this_application_can_prove() {
        let reply = "{\"steps\": [{\"id\": \"Measure\", \"objective\": \"measure the tree\", \
                     \"acceptance\": [\"directory.measured\"]}, {\"id\": \"survey-host\", \
                     \"objective\": \"read the host\", \"acceptance\": [\"runtime.system\"]}]}";
        let steps = parse_steps(reply, &offerings(), MAX_STEPS).unwrap();
        assert_eq!(steps.len(), 2);
        // Identifiers are normalised, so a model's capitalisation cannot produce two ids that
        // differ only by case, and the order the model gave is kept.
        assert_eq!(steps[0].id, "measure");
        assert_eq!(steps[0].acceptance, vec!["directory.measured".to_string()]);
        assert_eq!(steps[1].id, "survey-host");
        // A criterion nothing can prove is refused instead of accepted: such a step could never
        // complete, and the owner would find out only after the work had run.
        let unprovable = "{\"steps\": [{\"id\": \"a\", \"objective\": \"do it\", \
                          \"acceptance\": [\"the model says so\"]}]}";
        assert_eq!(
            parse_steps(unprovable, &offerings(), MAX_STEPS),
            Err(PlanError::UnprovableCriterion("the model says so".into()))
        );
        // A step with no acceptance at all is malformed, not a step that completes by itself.
        let empty = "{\"steps\": [{\"id\": \"a\", \"objective\": \"do it\"}]}";
        assert!(matches!(
            parse_steps(empty, &offerings(), MAX_STEPS),
            Err(PlanError::Malformed(_))
        ));
    }

    #[test]
    fn the_planner_dispatches_through_the_admitted_path_and_books_its_usage() {
        let dir = tempfile::tempdir().unwrap();
        let reply = "{\"operations\": [{\"id\": \"measure\", \"capability\": \"runtime.inventory\", \
                     \"intent\": \"measure the tree\", \"input\": \"path=/tmp/work\"}]}";
        let backend = ScriptedBackend::answering(&[reply]);
        let prompts = backend.prompts();
        let (mut planner, ledger) = planner(&dir, backend);
        let operations = Planner::plan(&mut planner, &spec()).unwrap();
        assert_eq!(operations.len(), 1);
        assert_eq!(operations[0].capability, "runtime.inventory");
        // The request really went through admission and the durable ledger: the receipt the
        // dispatcher built is what the usage reports.
        assert_eq!(planner.usage().requests, 1);
        assert!(planner.usage().charged_tokens > 0);
        assert_eq!(planner.usage().last_connection.as_deref(), Some("default"));
        assert_eq!(planner.usage().last_model.as_deref(), Some("tiny"));
        assert_eq!(*planner.signal(), Signal::None);
        let ledger = ledger.lock().unwrap();
        assert!(
            ledger.is_dirty() || ledger.path().is_some(),
            "the ledger is the durable one"
        );
        // The prompt really carried the closed vocabulary, so the model was told what it may not
        // invent rather than being trusted to guess.
        let sent = prompts.lock().unwrap().clone();
        assert_eq!(sent.len(), 1);
        assert!(sent[0].contains("runtime.inventory"), "{}", sent[0]);
        assert!(sent[0].contains("directory.measured"), "{}", sent[0]);
    }

    #[test]
    fn a_provider_that_stops_answering_is_a_provider_side_signal_and_no_operations() {
        let dir = tempfile::tempdir().unwrap();
        let (mut planner, _ledger) = planner(
            &dir,
            ScriptedBackend::failing(LlmError {
                message: "the connection was reset".into(),
                notice: None,
                transport: Some(rc_llm::http::HttpErrorKind::Connection),
            }),
        );
        let refusal = Planner::plan(&mut planner, &spec()).unwrap_err();
        assert!(
            refusal.starts_with("workload.plan.unavailable"),
            "{refusal}"
        );
        assert!(planner.signal().is_provider_side());
        // A transport failure says nothing about remaining capacity, so no reading is invented.
        assert_eq!(planner.usage().charged_tokens, 0);
    }

    #[test]
    fn a_rate_limited_provider_keeps_its_announced_delay_and_produces_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let (mut planner, _ledger) = planner(
            &dir,
            ScriptedBackend::failing(LlmError {
                message: "the server answered 429 for /api/chat".into(),
                notice: Some(rc_llm::ProviderNotice::new(429, Some(30), "{}")),
                transport: None,
            }),
        );
        let refusal = Planner::plan(&mut planner, &spec()).unwrap_err();
        assert!(
            refusal.starts_with("workload.plan.rate_limited"),
            "{refusal}"
        );
        let Signal::RateLimited { until } = planner.signal() else {
            panic!("a 429 is a rate limit, not an unexplained failure");
        };
        // The delay is the provider's own announcement, not a guess about its allowance.
        assert_eq!(*until, NOON + 30);
    }

    #[test]
    fn the_prompts_state_the_closed_vocabulary_and_the_prohibitions() {
        let prompt = operations_prompt(
            "survey",
            "measure the workspace",
            &spec(),
            &offerings(),
            MAX_OPERATIONS,
        );
        for offering in offerings() {
            assert!(prompt.contains(&offering.capability), "{prompt}");
        }
        assert!(prompt.contains("directory.measured"));
        assert!(prompt.contains("Do not invent keys"));
        assert!(prompt.contains("never declare an external effect"));
        // The step plan prompt names the provable criteria, because acceptance has to come from
        // them, and it names the bound.
        let steps = steps_prompt("survey", "measure the workspace", &offerings(), MAX_STEPS);
        assert!(steps.contains("runtime.inventory: proves runtime.inventory, directory.measured"));
        assert!(steps.contains(&MAX_STEPS.to_string()));
        assert!(steps.contains("Never invent a criterion"));
    }

    #[test]
    fn a_model_cannot_smuggle_a_huge_field_into_the_record() {
        let huge = "y".repeat(10_000);
        let reply = format!(
            "{{\"operations\": [{{\"id\": \"a\", \"capability\": \"runtime.system\", \
             \"intent\": \"{huge}\", \"input\": \"\"}}]}}"
        );
        let operations = parse_operations(&reply, &offerings(), false, MAX_OPERATIONS).unwrap();
        assert!(operations[0].intent.chars().count() <= MAX_FIELD_CHARS);
        // A control character is not carried into the prompt or the record.
        let prompt = operations_prompt("a\u{7}b", "o", &spec(), &offerings(), MAX_OPERATIONS);
        assert!(!prompt.contains('\u{7}'));
    }
}
