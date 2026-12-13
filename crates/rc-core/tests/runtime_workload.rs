//! A real workload: authorized read-only inspection that produces a reviewed artifact.
//!
//! This is the first executor run that is not synthetic. Every step uses a capability the
//! application already owns, decides authorization through the real policy engine, records
//! every transition in the journal, and finishes by placing one new file through the guarded
//! no-replace placement.
//!
//! The three properties this file exists to demonstrate:
//!
//! * **authorization is the application's**, not the executor's — a denied read never reaches
//!   the reader, and a create the policy does not grant is refused rather than attempted;
//! * **progress is inspectable and resumable** — the run can be stopped between steps, the
//!   journal states exactly where it stopped, and a later run continues from there without
//!   repeating a verified step;
//! * **the artifact is reviewed** — it is created only after the evidence for its criteria
//!   exists, and it never replaces a file that is already there.

use rc_core::executor::{
    self, Approval, AuthDecision, Mode, PlannedOperation, Planner, StopReason, Tool,
};
use rc_core::knowledge::Privacy;
use rc_core::policy::Policy;
use rc_core::runtime_tools::{
    ArtifactTool, CAPABILITY_ARTIFACT, CAPABILITY_INSPECT, CAPABILITY_INVENTORY, CAPABILITY_SYSTEM,
    InspectTool, InventoryTool, PolicyAuthorizer, SystemTool,
};
use rc_core::workload::{Evidence, Journal, Session, StepSpec, StepState, Workload};
use std::path::PathBuf;

/// The verifier for this workload: a criterion is answered by evidence that names it, and a
/// model-style claim never counts.
#[derive(Default)]
struct CriteriaVerifier;

impl executor::Verifier for CriteriaVerifier {
    fn verify(&mut self, spec: &StepSpec, observed: &[Evidence]) -> Vec<Evidence> {
        observed
            .iter()
            .filter(|evidence| evidence.kind.satisfies())
            .filter(|evidence| spec.acceptance.contains(&evidence.criterion))
            .cloned()
            .collect()
    }
}

/// Plans the three steps of one documentation workload.
///
/// The plan is a pure function of the directory and the file, so a resume produces the same
/// operations with the same identifiers.
struct DocumentationPlanner {
    directory: PathBuf,
    file: PathBuf,
    artifact_directory: PathBuf,
    artifact_name: String,
}

impl Planner for DocumentationPlanner {
    fn plan(&mut self, spec: &StepSpec) -> Result<Vec<PlannedOperation>, String> {
        match spec.id.as_str() {
            "measure" => Ok(vec![
                PlannedOperation::new(
                    "system-1",
                    CAPABILITY_SYSTEM,
                    "read the host inventory",
                    String::new(),
                )
                .needing(executor::Needs {
                    tokens: Some(10),
                    disk_bytes: Some(0),
                }),
                PlannedOperation::new(
                    "inventory-1",
                    CAPABILITY_INVENTORY,
                    "measure the directory",
                    format!("path={};depth=2", self.directory.display()),
                )
                .needing(executor::Needs {
                    tokens: Some(20),
                    disk_bytes: Some(0),
                }),
            ]),
            "inspect" => Ok(vec![PlannedOperation::new(
                "inspect-1",
                CAPABILITY_INSPECT,
                "read the file under review",
                format!("path={}", self.file.display()),
            )]),
            "document" => Ok(vec![PlannedOperation::new(
                "artifact-1",
                CAPABILITY_ARTIFACT,
                "place the reviewed document",
                format!(
                    "directory={};name={};body={}",
                    self.artifact_directory.display(),
                    self.artifact_name,
                    "# Directory report\n\nProduced by an authorized workload.\n"
                ),
            )]),
            other => Err(format!("runtime.unknown_step: {other}")),
        }
    }
}

fn spec(id: &str, objective: &str, criteria: &[&str]) -> StepSpec {
    let mut spec = StepSpec::new(id, objective);
    for criterion in criteria {
        spec = spec.accepting(*criterion);
    }
    spec
}

fn allow(_spec: &StepSpec, _operation: Option<&PlannedOperation>) -> Approval {
    Approval::Allow
}

fn never() -> bool {
    false
}

fn private_dir() -> tempfile::TempDir {
    let builder = tempfile::Builder::new();
    #[cfg(unix)]
    let builder = {
        use std::os::unix::fs::PermissionsExt;
        let mut builder = builder;
        builder.permissions(std::fs::Permissions::from_mode(0o700));
        builder
    };
    builder.tempdir().unwrap()
}

/// A subdirectory the guarded placement will accept.
fn private_subdir(parent: &std::path::Path, name: &str) -> PathBuf {
    let path = parent.join(name);
    std::fs::create_dir_all(&path).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    path
}

/// Build the three-step workload through the journal, as a caller would.
fn workload(journal: &Journal, id: &str) -> Workload {
    let mut workload = Workload::new(id, "document one directory", 1);
    {
        let mut session = Session::open(&mut workload, journal, 1).unwrap();
        session
            .add(spec(
                "measure",
                "measure the directory and the host",
                &["runtime.system", "directory.measured"],
            ))
            .unwrap();
        session
            .add(
                spec("inspect", "read the file under review", &["file.inspected"]).after("measure"),
            )
            .unwrap();
        session
            .add(
                spec(
                    "document",
                    "place the reviewed document",
                    &["artifact.created"],
                )
                .after("inspect"),
            )
            .unwrap();
    }
    journal.load(id).unwrap()
}

#[test]
fn an_authorized_workload_produces_one_reviewed_artifact_and_resumes_after_a_stop() {
    assert_workload_resumes(false);
}

#[test]
fn a_capacity_warning_checkpoints_the_workload_and_the_fixed_plan_resumes_it() {
    assert_workload_resumes(true);
}

fn assert_workload_resumes(capacity_warning: bool) {
    let settings = rc_core::config::Settings::from_toml(if capacity_warning {
        "[agent]\ncapacity_warning_percent = 15"
    } else {
        ""
    })
    .unwrap();
    struct MeteredPlanner<'a> {
        plan: &'a mut DocumentationPlanner,
        checks: u8,
    }

    impl Planner for MeteredPlanner<'_> {
        fn plan(&mut self, spec: &StepSpec) -> Result<Vec<PlannedOperation>, String> {
            self.plan.plan(spec)
        }

        fn capacity(&mut self, provider: &str) -> Option<rc_core::provider_capacity::Snapshot> {
            assert_eq!(provider, "provider:local");
            self.checks += 1;
            rc_core::provider_capacity::Snapshot::new(
                if self.checks == 3 { 1200 } else { 3500 },
                None,
            )
        }
    }

    let root = private_dir();
    let measured = private_subdir(root.path(), "project");
    std::fs::write(measured.join("README.md"), b"# Project\nA small tool.\n").unwrap();
    std::fs::write(measured.join("notes.txt"), b"notes").unwrap();
    let artifact_directory = private_subdir(root.path(), "out");

    let profile = tempfile::tempdir().unwrap();
    let journal = Journal::in_profile(profile.path());

    // The owner's policy: reading anything, writing only inside the artifact directory.
    let mut policy = Policy::for_user_profile(None);
    policy.grant(
        rc_core::policy::Grant::new(
            "workload-output",
            "the reviewed output folder",
            &[
                rc_core::policy::Operation::Create,
                rc_core::policy::Operation::Write,
            ],
        )
        .root(artifact_directory.clone()),
    );

    let mut workload = workload(&journal, "documentation-run");
    let mut planner = DocumentationPlanner {
        directory: measured.clone(),
        file: measured.join("README.md"),
        artifact_directory: artifact_directory.clone(),
        artifact_name: "report.md".into(),
    };
    let mut inventory = InventoryTool::new(&policy);
    let mut tools: [&mut dyn Tool; 4] = [
        &mut SystemTool,
        &mut inventory,
        &mut InspectTool::new(&policy, Privacy::Local),
        &mut ArtifactTool,
    ];
    let mut verifier = CriteriaVerifier;

    // --- first run: two steps, then the caller stops --------------------------------
    {
        let mut session = Session::open(&mut workload, &journal, 1).unwrap();
        let mut authorizer = PolicyAuthorizer::new(&policy, 1_796_000_000);
        let mut metered = MeteredPlanner {
            plan: &mut planner,
            checks: 0,
        };
        let (outcomes, stop) = executor::run(
            &mut session,
            &mut tools,
            if capacity_warning {
                &mut metered
            } else {
                metered.plan
            },
            &mut authorizer,
            &mut verifier,
            Mode::Automatic,
            executor::Resources {
                remaining_tokens: Some(1_000),
                free_disk_bytes: Some(1_000_000),
                capacity_warning: settings.agent.capacity_warning_percent,
            },
            "provider:local",
            if capacity_warning { 3 } else { 2 },
            &never,
            allow,
        );
        if capacity_warning {
            assert!(matches!(stop, StopReason::ProviderCapacity(_)), "{stop:?}");
        } else {
            assert_eq!(stop, StopReason::StepLimit(2), "{outcomes:?}");
        }
        assert_eq!(outcomes.len(), 2);
        assert!(outcomes.iter().all(|outcome| outcome.completed()));
        // The real authorization engine decided every operation.
        assert_eq!(authorizer.decisions().len(), 3);
        assert!(
            authorizer
                .decisions()
                .iter()
                .all(|(_, decision)| *decision == AuthDecision::Allowed),
            "decisions: {:?}",
            authorizer.decisions()
        );
    }

    // The journal, not the caller, says where the run stands.
    let midway = journal.load("documentation-run").unwrap();
    assert_eq!(midway.capacity_pause.is_some(), capacity_warning);
    assert_eq!(midway.step("measure").unwrap().state, StepState::Completed);
    assert_eq!(midway.step("inspect").unwrap().state, StepState::Completed);
    assert_eq!(midway.step("document").unwrap().state, StepState::Pending);
    assert!(!artifact_directory.join("report.md").exists());
    assert_eq!(
        executor::progress(
            &Session::open(&mut journal.load("documentation-run").unwrap(), &journal, 2).unwrap()
        ),
        (2, 3)
    );

    // --- resume: the remaining step, with no repeated work -------------------------
    let mut resumed = journal.load("documentation-run").unwrap();
    let mut session = Session::open(&mut resumed, &journal, 3).unwrap();
    let mut authorizer = PolicyAuthorizer::new(&policy, 1_796_000_000);
    let provider = if capacity_warning {
        let (outcomes, stop) = executor::run(
            &mut session,
            &mut tools,
            &mut planner,
            &mut authorizer,
            &mut verifier,
            Mode::Automatic,
            executor::Resources::default(),
            "provider:local",
            4,
            &never,
            allow,
        );
        assert!(outcomes.is_empty());
        assert!(matches!(stop, StopReason::ProviderCapacity(_)));
        assert!(authorizer.decisions().is_empty());
        assert!(
            executor::reconcile_after_interruption(&mut session, "capacity change")
                .unwrap()
                .is_empty()
        );
        session.resume_with("deterministic", 4).unwrap();
        "deterministic"
    } else {
        "provider:local"
    };
    let (outcomes, stop) = executor::run(
        &mut session,
        &mut tools,
        &mut planner,
        &mut authorizer,
        &mut verifier,
        Mode::Automatic,
        executor::Resources::default(),
        provider,
        4,
        &never,
        allow,
    );
    assert_eq!(stop, StopReason::Finished, "{outcomes:?}");
    assert_eq!(outcomes.len(), 1, "only the remaining step ran");
    assert_eq!(outcomes[0].step(), "document");
    assert_eq!(authorizer.decisions().len(), 1, "only its own operation");

    // The artifact is there, with the guarded placement's rules intact.
    let created = artifact_directory.join("report.md");
    let body = std::fs::read_to_string(&created).unwrap();
    assert!(body.contains("# Directory report"), "{body}");
    assert_eq!(
        std::fs::read_to_string(measured.join("README.md")).unwrap(),
        "# Project\nA small tool.\n",
        "the inputs are untouched"
    );
    // Every step is completed and durably recorded.
    let finished = journal.load("documentation-run").unwrap();
    assert!(finished.complete());
    assert!(
        finished.revision >= 15,
        "every transition advanced the record: {}",
        finished.revision
    );
    let recorded = finished.step("document").unwrap();
    assert_eq!(recorded.changed.len(), 1);
    assert!(recorded.changed[0].fingerprint.is_some());

    // A second attempt at the same artifact name is refused, not overwritten.
    let mut second = Workload::new("second-run", "again", 1);
    {
        let mut session = Session::open(&mut second, &journal, 4).unwrap();
        session
            .add(spec(
                "document",
                "place the reviewed document again",
                &["artifact.created"],
            ))
            .unwrap();
    }
    let mut session = Session::open(&mut second, &journal, 5).unwrap();
    let mut authorizer = PolicyAuthorizer::new(&policy, 1_796_000_000);
    let (outcomes, _stop) = executor::run(
        &mut session,
        &mut tools,
        &mut planner,
        &mut authorizer,
        &mut verifier,
        Mode::Automatic,
        executor::Resources::default(),
        "provider:local",
        2,
        &never,
        allow,
    );
    assert!(
        matches!(outcomes[0], executor::StepOutcome::Failed { .. }),
        "a collision is reported: {outcomes:?}"
    );
    assert_eq!(
        std::fs::read_to_string(&created).unwrap(),
        body,
        "the existing artifact is intact"
    );
}

#[test]
fn a_denied_read_never_reaches_the_reader() {
    let root = private_dir();
    let secret = root.path().join("secret.txt");
    std::fs::write(&secret, b"private").unwrap();
    let profile = tempfile::tempdir().unwrap();
    let journal = Journal::in_profile(profile.path());

    // The owner denied this path, so the policy refuses it.
    let mut policy = Policy::for_user_profile(None);
    policy.deny_paths.push(secret.clone());

    let mut workload = Workload::new("denied-run", "read a denied file", 1);
    {
        let mut session = Session::open(&mut workload, &journal, 1).unwrap();
        session
            .add(spec("inspect", "read the file", &["file.inspected"]))
            .unwrap();
    }
    let mut session = Session::open(&mut workload, &journal, 2).unwrap();
    let mut planner = DocumentationPlanner {
        directory: root.path().to_path_buf(),
        file: secret.clone(),
        artifact_directory: root.path().to_path_buf(),
        artifact_name: "x.md".into(),
    };
    let mut tools: [&mut dyn Tool; 1] = [&mut InspectTool::new(&policy, Privacy::Public)];
    let mut authorizer = PolicyAuthorizer::new(&policy, 1_796_000_000);
    let mut verifier = CriteriaVerifier;
    let (outcomes, stop) = executor::run(
        &mut session,
        &mut tools,
        &mut planner,
        &mut authorizer,
        &mut verifier,
        Mode::Automatic,
        executor::Resources::default(),
        "provider:local",
        2,
        &never,
        allow,
    );
    assert!(
        matches!(stop, StopReason::Refused { .. }),
        "the policy refusal stops the step: {stop:?}"
    );
    assert!(!outcomes[0].completed());
    assert!(matches!(
        authorizer.decisions()[0].1,
        AuthDecision::Refused(_)
    ));
    assert_eq!(
        journal
            .load("denied-run")
            .unwrap()
            .step("inspect")
            .unwrap()
            .state,
        StepState::Pending,
        "nothing was recorded for a step that was never authorized"
    );
}

#[test]
fn a_create_outside_the_granted_root_is_refused_before_anything_is_written() {
    let root = private_dir();
    let allowed = root.path().join("allowed");
    let forbidden = root.path().join("forbidden");
    std::fs::create_dir_all(&allowed).unwrap();
    std::fs::create_dir_all(&forbidden).unwrap();
    let mut policy = Policy::for_user_profile(None);
    policy.grant(
        rc_core::policy::Grant::new(
            "workload-output",
            "the reviewed output folder",
            &[rc_core::policy::Operation::Create],
        )
        .root(allowed.clone()),
    );
    let profile = tempfile::tempdir().unwrap();
    let journal = Journal::in_profile(profile.path());

    let mut workload = Workload::new("refused-run", "write outside the grant", 1);
    {
        let mut session = Session::open(&mut workload, &journal, 1).unwrap();
        session
            .add(spec("document", "place a document", &["artifact.created"]))
            .unwrap();
    }
    let mut session = Session::open(&mut workload, &journal, 2).unwrap();
    let mut planner = DocumentationPlanner {
        directory: root.path().to_path_buf(),
        file: root.path().to_path_buf(),
        artifact_directory: forbidden.clone(),
        artifact_name: "report.md".into(),
    };
    let mut tools: [&mut dyn Tool; 1] = [&mut ArtifactTool];
    let mut authorizer = PolicyAuthorizer::new(&policy, 1_796_000_000);
    let mut verifier = CriteriaVerifier;
    let (_outcomes, stop) = executor::run(
        &mut session,
        &mut tools,
        &mut planner,
        &mut authorizer,
        &mut verifier,
        Mode::Automatic,
        executor::Resources::default(),
        "provider:local",
        2,
        &never,
        allow,
    );
    assert!(matches!(stop, StopReason::Refused { .. }), "{stop:?}");
    assert!(
        !forbidden.join("report.md").exists(),
        "a refused create writes nothing"
    );
}
