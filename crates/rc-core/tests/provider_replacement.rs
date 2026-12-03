//! End-to-end acceptance: a workload survives its model becoming unavailable.
//!
//! The scenario the roadmap asks for, exercised headlessly and against deterministic tools:
//!
//! 1. provider A receives a multi-step workload;
//! 2. it completes and verifies the first steps;
//! 3. it becomes unavailable;
//! 4. the executor detects it and stops;
//! 5. the journal holds the real state;
//! 6. the unfinished work is reconciled rather than replayed;
//! 7. provider B is chosen and independently evaluated;
//! 8. a fresh context is assembled for B;
//! 9. B finishes the remaining steps;
//! 10. nothing that was already verified is done twice.
//!
//! Two providers with different context capacities are used, because "same model name" is not
//! "same capability". No paid inference is involved: a provider here is a capacity plus a
//! reachability flag, and the tools are deterministic.

use rc_core::context::{self, ContextRefusal, EstimatedCounter, Request};
use rc_core::executor::{
    self, AcceptObservations, Approval, GrantAll, Mode, PlannedOperation, Planner, StopReason,
    Tool, ToolResult,
};
use rc_core::knowledge::{
    Applicability, KnowledgeKind, KnowledgeStore, Privacy, Record, Verification,
};
use rc_core::workload::{Evidence, Journal, Resolution, Session, StepSpec, StepState, Workload};
use std::cell::RefCell;
use std::rc::Rc;

/// One model available to the workload.
struct Provider {
    label: &'static str,
    /// Bytes of context this model can hold, in tokens.
    capacity: u64,
    /// Whether it is still reachable.
    available: Rc<RefCell<bool>>,
    /// Privacy it is permitted to see.
    privacy: Privacy,
}

impl Provider {
    fn allows(&self, privacy: Privacy) -> bool {
        privacy <= self.privacy
    }
}

/// A tool that performs one operation and records it.
///
/// It answers the criteria the plan names, so completion rests on typed evidence rather than
/// on the planner's word.
struct WorkingTool {
    provider: Provider,
    /// Every operation performed, in order, as `provider/step/operation`.
    performed: Rc<RefCell<Vec<String>>>,
    /// Chosen per operation when the provider is unavailable.
    when_unavailable: Unavailable,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Unavailable {
    /// The tool refuses before doing anything: the effect certainly did not happen.
    RefuseBefore,
    /// The tool may have acted: the effect is unknown.
    UncertainAfter,
}

impl Tool for WorkingTool {
    fn capability(&self) -> &str {
        "workflow.record"
    }

    fn run(&mut self, request: &rc_core::executor::OperationRequest) -> ToolResult {
        if !*self.provider.available.borrow() {
            return match self.when_unavailable {
                Unavailable::RefuseBefore => ToolResult::Failed {
                    detail: format!("{} is unavailable", self.provider.label),
                },
                Unavailable::UncertainAfter => ToolResult::Unknown {
                    detail: format!("{} may have written before it stopped", self.provider.label),
                },
            };
        }
        self.performed.borrow_mut().push(format!(
            "{}/{}/{}",
            self.provider.label, request.step, request.operation
        ));
        let criteria: Vec<String> = request
            .input
            .split('|')
            .filter(|item| !item.is_empty())
            .map(str::to_string)
            .collect();
        ToolResult::Done {
            detail: format!("{} recorded {}", self.provider.label, request.step),
            evidence: criteria
                .iter()
                .map(|criterion| {
                    Evidence::new(
                        criterion.clone(),
                        rc_core::workload::EvidenceKind::IndependentTest,
                        "the deterministic tool observed it",
                    )
                })
                .collect(),
            changed: Vec::new(),
            limitations: Vec::new(),
            spent: None,
        }
    }
}

/// A planner that behaves like a model: it assembles a context for its provider first and
/// refuses the step when that context cannot be built.
struct ProviderPlanner {
    provider: Provider,
    knowledge: Rc<KnowledgeStore>,
    mandatory: Vec<String>,
    /// Capabilities this provider does not have, regardless of capacity.
    missing: Vec<&'static str>,
}

impl Planner for ProviderPlanner {
    fn plan(&mut self, spec: &StepSpec) -> Result<Vec<PlannedOperation>, String> {
        if !*self.provider.available.borrow() {
            return Err(format!("{} is unavailable", self.provider.label));
        }
        if let Some(capability) = self
            .missing
            .iter()
            .find(|capability| spec.objective.contains(**capability))
        {
            return Err(format!(
                "{} does not offer {capability}",
                self.provider.label
            ));
        }
        let request = Request::new(&spec.objective)
            .accepting(format!("{} is recorded", spec.id))
            .disclosing(self.provider.privacy)
            .about(std::slice::from_ref(&spec.id));
        let request = self
            .mandatory
            .iter()
            .fold(request, |request, rule| request.requiring(rule));
        let records = self.knowledge.all();
        match context::assemble(
            &request,
            &records,
            None,
            self.provider.capacity,
            &EstimatedCounter,
            chrono::Local::now().timestamp(),
        ) {
            Ok(assembled) => {
                let criteria: Vec<String> = assembled
                    .texts()
                    .iter()
                    .filter(|text| text.starts_with("Acceptance: "))
                    .map(|text| text.trim_start_matches("Acceptance: ").to_string())
                    .collect();
                Ok(vec![PlannedOperation::new(
                    "record",
                    "workflow.record",
                    format!("record {}", spec.id),
                    criteria.join("|"),
                )])
            }
            Err(ContextRefusal::MandatoryTooLarge { needed, capacity }) => Err(format!(
                "context.mandatory_too_large: {needed} > {capacity}"
            )),
            Err(other) => Err(format!("context refused: {other:?}")),
        }
    }
}

fn spec(id: &str) -> StepSpec {
    StepSpec::new(id, format!("record {id}")).accepting(format!("{id} is recorded"))
}

fn allow(_spec: &StepSpec, _operation: Option<&PlannedOperation>) -> Approval {
    Approval::Allow
}

fn never() -> bool {
    false
}

fn four_steps(journal: &'static Journal, id: &str) -> Session<'static> {
    let workload: &'static mut Workload = Box::leak(Box::new(Workload::new(id, "ship it", 1)));
    let mut session = Session::open(workload, journal, 1).unwrap();
    session.add(spec("inventory")).unwrap();
    session.add(spec("design").after("inventory")).unwrap();
    session.add(spec("implement").after("design")).unwrap();
    session.add(spec("verify").after("implement")).unwrap();
    session
}

#[test]
fn a_workload_finishes_under_a_second_provider_without_repeating_verified_work() {
    let profile = tempfile::tempdir().unwrap();
    let journal: &'static Journal = Box::leak(Box::new(Journal::in_profile(profile.path())));
    let knowledge = Rc::new(KnowledgeStore::in_profile(profile.path()));
    let mut decision = Record::new(
        KnowledgeKind::OwnerDecision,
        "Placement guards stay",
        "The destination restrictions are not relaxed yet.",
        "Docs/OwnerDecisions",
        10,
    )
    .verified(Verification::Verified)
    .privacy(Privacy::Public)
    .applying_to(Applicability::component("inventory"));
    knowledge.put(&mut decision, 10).unwrap();

    let performed: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));

    // --- provider A: small context, then it goes away -------------------------------
    let a_available = Rc::new(RefCell::new(true));
    let a = Provider {
        label: "provider:a",
        capacity: 8_000,
        available: a_available.clone(),
        privacy: Privacy::Local,
    };
    let mut a_planner = ProviderPlanner {
        provider: Provider {
            label: "provider:a",
            capacity: 8_000,
            available: a_available.clone(),
            privacy: Privacy::Local,
        },
        knowledge: knowledge.clone(),
        mandatory: Vec::new(),
        missing: Vec::new(),
    };
    let mut a_tool = WorkingTool {
        provider: Provider {
            label: "provider:a",
            capacity: 8_000,
            available: a_available.clone(),
            privacy: Privacy::Local,
        },
        performed: performed.clone(),
        when_unavailable: Unavailable::RefuseBefore,
    };
    let mut session = four_steps(journal, "ship-it");
    let mut tools: Vec<&mut dyn Tool> = vec![&mut a_tool];
    let (first, stop) = executor::run(
        &mut session,
        &mut tools,
        &mut a_planner,
        &mut GrantAll,
        &mut AcceptObservations,
        Mode::Automatic,
        Default::default(),
        a.label,
        2,
        &never,
        allow,
    );
    assert_eq!(stop, StopReason::StepLimit(2), "{first:?}");
    assert!(first.iter().all(|outcome| outcome.completed()));
    // Provider A went away between steps.
    *a_available.borrow_mut() = false;

    let after_a = journal.load("ship-it").unwrap();
    assert_eq!(
        after_a.step("inventory").unwrap().state,
        StepState::Completed
    );
    assert_eq!(after_a.step("design").unwrap().state, StepState::Completed);
    assert_eq!(after_a.step("implement").unwrap().state, StepState::Pending);
    assert_eq!(
        after_a.next_ready().map(|spec| spec.id.as_str()),
        Some("implement"),
        "the journal, not a conversation, says where the work stands"
    );

    // --- the interruption is detected and reconciled --------------------------------
    let (second, stop) = executor::run(
        &mut session,
        &mut tools,
        &mut a_planner,
        &mut GrantAll,
        &mut AcceptObservations,
        Mode::Automatic,
        Default::default(),
        a.label,
        4,
        &never,
        allow,
    );
    assert!(
        matches!(stop, StopReason::Refused { ref step, .. } if step == "implement"),
        "{stop:?}"
    );
    assert!(second.iter().all(|outcome| !outcome.completed()));
    // Reconciliation classifies the remaining work; it does not execute it.
    let resolutions = executor::reconcile_after_interruption(&mut session, "provider A vanished")
        .expect("reconciliation is recorded");
    assert!(
        resolutions.is_empty(),
        "nothing was started, so nothing needs a human: {resolutions:?}"
    );
    assert_eq!(
        journal
            .load("ship-it")
            .unwrap()
            .step("implement")
            .unwrap()
            .state,
        StepState::Pending
    );
    drop(session);

    // --- provider B: larger context, evaluated independently ------------------------
    let b = Provider {
        label: "provider:b",
        capacity: 64_000,
        available: Rc::new(RefCell::new(true)),
        privacy: Privacy::Local,
    };
    // Its own privacy and capability are checked, not inherited from A.
    let required = Privacy::Local;
    assert!(b.allows(required), "B may see this workload's material");
    let mut b_planner = ProviderPlanner {
        provider: Provider {
            label: "provider:b",
            capacity: b.capacity,
            available: b.available.clone(),
            privacy: b.privacy,
        },
        knowledge: knowledge.clone(),
        mandatory: Vec::new(),
        missing: Vec::new(),
    };
    let mut b_tool = WorkingTool {
        provider: Provider {
            label: "provider:b",
            capacity: b.capacity,
            available: b.available.clone(),
            privacy: b.privacy,
        },
        performed: performed.clone(),
        when_unavailable: Unavailable::RefuseBefore,
    };
    // A fresh context is assembled for B from durable state, not from A's conversation.
    let request = Request::new("finish the remaining steps")
        .accepting("implement is recorded")
        .disclosing(b.privacy)
        .requiring("Owner decisions are never silently discarded");
    let assembled = context::assemble(
        &request,
        &knowledge.all(),
        Some(&journal.load("ship-it").unwrap()),
        b.capacity,
        &EstimatedCounter,
        20,
    )
    .expect("B can hold the context");
    assert!(
        assembled.texts().join("\n").contains("design: completed"),
        "B is told what is already verified"
    );

    let mut resumed_workload = journal.load("ship-it").unwrap();
    let mut session = Session::open(&mut resumed_workload, journal, 21).expect("the lease is free");
    // The lease belonged to A's session, which is gone.
    assert_eq!(
        session.workload().provider.as_deref(),
        Some("provider:a"),
        "the record still says who prepared it"
    );
    session.resume_with(b.label, 21).unwrap();
    let mut tools: Vec<&mut dyn Tool> = vec![&mut b_tool];
    let (third, stop) = executor::run(
        &mut session,
        &mut tools,
        &mut b_planner,
        &mut GrantAll,
        &mut AcceptObservations,
        Mode::Automatic,
        Default::default(),
        b.label,
        8,
        &never,
        allow,
    );
    assert_eq!(stop, StopReason::Finished, "{third:?}");
    assert_eq!(third.len(), 2);

    // --- independent verification --------------------------------------------------
    let final_state = journal.load("ship-it").unwrap();
    assert!(final_state.complete(), "the workload finished");
    assert_eq!(final_state.provider.as_deref(), Some("provider:b"));
    let log = performed.borrow().clone();
    assert_eq!(
        log,
        [
            "provider:a/inventory/record",
            "provider:a/design/record",
            "provider:b/implement/record",
            "provider:b/verify/record",
        ],
        "verified work was not repeated by the replacement"
    );
    // Each step ran exactly once, under exactly one provider.
    for step in ["inventory", "design", "implement", "verify"] {
        assert_eq!(
            log.iter().filter(|entry| entry.contains(step)).count(),
            1,
            "{step} ran once"
        );
    }
    // The record of the switch is durable.
    assert_eq!(
        final_state.step("implement").unwrap().provider.as_deref(),
        Some("provider:b")
    );
    assert_eq!(
        final_state.step("design").unwrap().provider.as_deref(),
        Some("provider:a")
    );
    // The knowledge that guided the work is still current.
    assert!(
        knowledge
            .query(&rc_core::knowledge::Filter::current(), 30)
            .iter()
            .any(|record| record.title == "Placement guards stay")
    );
}

#[test]
fn an_unknown_external_effect_needs_a_human_and_is_never_repeated() {
    let profile = tempfile::tempdir().unwrap();
    let journal = Journal::in_profile(profile.path());
    let _knowledge = Rc::new(KnowledgeStore::in_profile(profile.path()));
    let performed: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
    let available = Rc::new(RefCell::new(true));
    // This tool may have acted before the provider vanished.
    let mut tool = WorkingTool {
        provider: Provider {
            label: "provider:a",
            capacity: 8_000,
            available: available.clone(),
            privacy: Privacy::Local,
        },
        performed: performed.clone(),
        when_unavailable: Unavailable::UncertainAfter,
    };
    let mut workload = Workload::new("w", "ship it", 1);
    let mut session = Session::open(&mut workload, &journal, 1).unwrap();
    session.add(spec("publish")).unwrap();
    session.add(spec("report").after("publish")).unwrap();
    // The provider disappears once the plan is made, between intent and effect.
    let mut tools: Vec<&mut dyn Tool> = vec![&mut tool];
    struct GoDark {
        available: Rc<RefCell<bool>>,
    }
    impl Planner for GoDark {
        fn plan(&mut self, spec: &StepSpec) -> Result<Vec<PlannedOperation>, String> {
            *self.available.borrow_mut() = false;
            Ok(vec![
                PlannedOperation::new(
                    "publish",
                    "workflow.record",
                    "publish",
                    format!("{} is recorded", spec.id),
                )
                .external(),
            ])
        }
    }
    let mut go_dark = GoDark {
        available: available.clone(),
    };
    let (outcomes, stop) = executor::run(
        &mut session,
        &mut tools,
        &mut go_dark,
        &mut GrantAll,
        &mut AcceptObservations,
        Mode::Automatic,
        Default::default(),
        "provider:a",
        4,
        &never,
        allow,
    );
    assert!(
        matches!(stop, StopReason::UnknownEffect { .. }),
        "an unknown effect stops the run: {stop:?}"
    );
    assert!(matches!(
        outcomes[0],
        executor::StepOutcome::UnknownEffect { .. }
    ));
    assert!(
        performed.borrow().is_empty(),
        "nothing was recorded as done"
    );
    let on_disk = journal.load("w").unwrap();
    assert_eq!(on_disk.step("publish").unwrap().state, StepState::Blocked);
    assert_eq!(
        on_disk.step("report").unwrap().state,
        StepState::Pending,
        "dependent work is not released"
    );
    // Reconciliation asks a human; it does not replay the operation.
    let resolutions =
        executor::reconcile_after_interruption(&mut session, "the publish may have happened")
            .unwrap();
    assert!(
        resolutions.is_empty(),
        "a blocked step is already classified"
    );
    // And a later run does not touch it.
    let mut tools: Vec<&mut dyn Tool> = vec![&mut tool];
    let (_again, stop) = executor::run(
        &mut session,
        &mut tools,
        &mut go_dark,
        &mut GrantAll,
        &mut AcceptObservations,
        Mode::Automatic,
        Default::default(),
        "provider:a",
        4,
        &never,
        allow,
    );
    assert!(matches!(stop, StopReason::Deadlocked), "{stop:?}");
    assert!(
        performed.borrow().is_empty(),
        "an unknown effect is never replayed"
    );
    // The human resolves it explicitly.
    session
        .reconcile_step(
            "publish",
            Resolution::Completed,
            vec![Evidence::new(
                "publish is recorded",
                rc_core::workload::EvidenceKind::HumanAcceptance,
                "the owner checked the target by hand",
            )],
            "confirmed by hand",
            40,
        )
        .unwrap();
    let on_disk = journal.load("w").unwrap();
    assert_eq!(on_disk.step("publish").unwrap().state, StepState::Completed);
    assert_eq!(
        on_disk.next_ready().map(|spec| spec.id.as_str()),
        Some("report"),
        "the dependent step is released only after a human said so"
    );
}

#[test]
fn a_provider_that_cannot_hold_the_context_refuses_the_step_rather_than_shrinking_it() {
    let profile = tempfile::tempdir().unwrap();
    let journal = Journal::in_profile(profile.path());
    let knowledge = Rc::new(KnowledgeStore::in_profile(profile.path()));
    // A step whose mandatory material cannot fit a small window.
    let mandatory: Vec<String> = (0..40)
        .map(|index| format!("Rule {index}: {}", "x".repeat(120)))
        .collect();
    let performed: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
    let small = Provider {
        label: "provider:small",
        capacity: 400,
        available: Rc::new(RefCell::new(true)),
        privacy: Privacy::Local,
    };
    let mut small_planner = ProviderPlanner {
        provider: Provider {
            label: "provider:small",
            capacity: small.capacity,
            available: small.available.clone(),
            privacy: Privacy::Local,
        },
        knowledge: knowledge.clone(),
        mandatory: mandatory.clone(),
        missing: Vec::new(),
    };
    let mut small_tool = WorkingTool {
        provider: Provider {
            label: "provider:small",
            capacity: small.capacity,
            available: small.available.clone(),
            privacy: Privacy::Local,
        },
        performed: performed.clone(),
        when_unavailable: Unavailable::RefuseBefore,
    };
    let mut workload = Workload::new("w", "ship it", 1);
    let mut session = Session::open(&mut workload, &journal, 1).unwrap();
    session.add(spec("write")).unwrap();
    let mut tools: Vec<&mut dyn Tool> = vec![&mut small_tool];
    let (outcomes, stop) = executor::run(
        &mut session,
        &mut tools,
        &mut small_planner,
        &mut GrantAll,
        &mut AcceptObservations,
        Mode::Automatic,
        Default::default(),
        small.label,
        4,
        &never,
        allow,
    );
    assert!(
        matches!(stop, StopReason::Refused { ref reason, .. } if reason.contains("context.mandatory_too_large")),
        "{stop:?}"
    );
    assert!(!outcomes[0].completed());
    assert!(performed.borrow().is_empty(), "nothing ran");
    assert_eq!(
        journal.load("w").unwrap().step("write").unwrap().state,
        StepState::Pending,
        "the step was never started, so nothing had to be undone"
    );

    // The same step fits a larger window, and the quality is not reduced to fit the small one.
    let large = Provider {
        label: "provider:large",
        capacity: 64_000,
        available: Rc::new(RefCell::new(true)),
        privacy: Privacy::Local,
    };
    let mut large_planner = ProviderPlanner {
        provider: Provider {
            label: "provider:large",
            capacity: large.capacity,
            available: large.available.clone(),
            privacy: Privacy::Local,
        },
        knowledge: knowledge.clone(),
        mandatory,
        missing: Vec::new(),
    };
    let mut large_tool = WorkingTool {
        provider: Provider {
            label: "provider:large",
            capacity: large.capacity,
            available: large.available.clone(),
            privacy: Privacy::Local,
        },
        performed: performed.clone(),
        when_unavailable: Unavailable::RefuseBefore,
    };
    let mut tools: Vec<&mut dyn Tool> = vec![&mut large_tool];
    let (_outcomes, stop) = executor::run(
        &mut session,
        &mut tools,
        &mut large_planner,
        &mut GrantAll,
        &mut AcceptObservations,
        Mode::Automatic,
        Default::default(),
        large.label,
        4,
        &never,
        allow,
    );
    assert_eq!(stop, StopReason::Finished, "{stop:?}");
    assert_eq!(performed.borrow().len(), 1);
    assert!(journal.load("w").unwrap().complete());
}

#[test]
fn a_provider_without_the_capability_is_refused_even_when_it_has_the_capacity() {
    let profile = tempfile::tempdir().unwrap();
    let journal = Journal::in_profile(profile.path());
    let knowledge = Rc::new(KnowledgeStore::in_profile(profile.path()));
    let performed: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
    let mut planner = ProviderPlanner {
        provider: Provider {
            label: "provider:text-only",
            capacity: 256_000,
            available: Rc::new(RefCell::new(true)),
            privacy: Privacy::Local,
        },
        knowledge: knowledge.clone(),
        mandatory: Vec::new(),
        // The step's objective names a capability this provider does not offer.
        missing: vec!["screenshot"],
    };
    let mut tool = WorkingTool {
        provider: Provider {
            label: "provider:text-only",
            capacity: 256_000,
            available: Rc::new(RefCell::new(true)),
            privacy: Privacy::Local,
        },
        performed: performed.clone(),
        when_unavailable: Unavailable::RefuseBefore,
    };
    let mut workload = Workload::new("w", "ship it", 1);
    let mut session = Session::open(&mut workload, &journal, 1).unwrap();
    session
        .add(
            StepSpec::new("capture", "take a screenshot of the panel")
                .accepting("the screenshot exists"),
        )
        .unwrap();
    let mut tools: Vec<&mut dyn Tool> = vec![&mut tool];
    let (_outcomes, stop) = executor::run(
        &mut session,
        &mut tools,
        &mut planner,
        &mut GrantAll,
        &mut AcceptObservations,
        Mode::Automatic,
        Default::default(),
        "provider:text-only",
        4,
        &never,
        allow,
    );
    assert!(
        matches!(stop, StopReason::Refused { ref reason, .. } if reason.contains("does not offer screenshot")),
        "{stop:?}"
    );
    assert!(performed.borrow().is_empty());
    assert_eq!(
        journal.load("w").unwrap().step("capture").unwrap().state,
        StepState::Pending
    );
}

#[test]
fn private_knowledge_is_not_carried_to_a_more_open_replacement_provider() {
    let profile = tempfile::tempdir().unwrap();
    let knowledge = KnowledgeStore::in_profile(profile.path());
    let mut private = Record::new(
        KnowledgeKind::VerifiedKnowledge,
        "internal endpoint",
        "the staging host is 10.0.0.4",
        "ops notes",
        10,
    )
    .verified(Verification::Verified)
    .privacy(Privacy::Private);
    knowledge.put(&mut private, 10).unwrap();
    let mut shareable = Record::new(
        KnowledgeKind::OwnerDecision,
        "Placement guards stay",
        "the restrictions are not relaxed",
        "Docs",
        10,
    )
    .verified(Verification::Verified)
    .privacy(Privacy::Public);
    knowledge.put(&mut shareable, 10).unwrap();

    let request = Request::new("finish the workload")
        .accepting("it is finished")
        .disclosing(Privacy::Public);
    let assembled = context::assemble(
        &request,
        &knowledge.all(),
        None,
        64_000,
        &EstimatedCounter,
        20,
    )
    .unwrap();
    let texts = assembled.texts().join("\n");
    assert!(texts.contains("Placement guards stay"));
    assert!(
        !texts.contains("10.0.0.4"),
        "private knowledge must not travel to a public provider: {texts}"
    );
    // The record is still there, and still available to a local provider.
    let local = context::assemble(
        &Request::new("finish the workload")
            .accepting("it is finished")
            .disclosing(Privacy::Private),
        &knowledge.all(),
        None,
        64_000,
        &EstimatedCounter,
        20,
    )
    .unwrap();
    assert!(local.texts().join("\n").contains("10.0.0.4"));
}
