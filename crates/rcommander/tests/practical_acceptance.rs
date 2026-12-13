//! Practical acceptance: the whole workflow, headless, in an isolated profile (priority 5).
//!
//! This is not a unit test of one seam. It walks the sequence an owner actually performs — configure a
//! provider, discover and select a model, describe an objective, review and approve the assignment,
//! start the work, answer the approval question, and then close and reopen the application — and it
//! checks the durable record after each step.
//!
//! Everything external is a fixture: the model is a scripted backend, the provider listing is an
//! in-process object, and the workspace and profile are temporary directories. Nothing here contacts a
//! provider, spends money or touches the owner's real configuration.

use rc_core::config::Settings;
use rc_core::location::Location;
use rc_core::model_catalog::{Capability, ModelCatalog, ModelProfile, RoutingPreference};
use rc_core::providers::ProviderConnection;
use rc_core::workload::{AssignmentDecision, Journal, StepState, Workload};
use rc_llm::{ChatReply, ChatRequest, LlmError, Model as ListedModel, Provider};
use rc_runtime::workload_approval::{ApprovalDecision, ApprovalScope};
use rcommander::model::{CommandOutcome, Dialog, Model};
use std::sync::Mutex;
use std::time::Duration;

/// A model backend that answers a step plan and then one artifact operation, and counts its calls.
struct ScriptedBackend {
    answers: Mutex<std::collections::VecDeque<String>>,
    calls: std::sync::atomic::AtomicUsize,
}

impl ScriptedBackend {
    fn new(answers: &[String]) -> Self {
        Self {
            answers: Mutex::new(answers.iter().cloned().collect()),
            calls: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    fn calls(&self) -> usize {
        self.calls.load(std::sync::atomic::Ordering::Relaxed)
    }
}

impl rc_runtime::Backend for ScriptedBackend {
    fn chat(
        &self,
        _resolved: &rc_core::providers::ResolvedModel,
        _request: &ChatRequest,
    ) -> Result<ChatReply, LlmError> {
        self.calls
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let content = self
            .answers
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| "{}".to_string());
        Ok(ChatReply {
            content,
            model: "tiny:1b".into(),
            done_reason: Some("stop".into()),
            prompt_tokens: Some(120),
            answer_tokens: Some(30),
            tool_calls: Vec::new(),
            reasoning: None,
        })
    }
}

/// A provider that lists one model, for the discovery step.
struct ListingProvider {
    listed: Mutex<Vec<ListedModel>>,
}

impl std::fmt::Debug for ListingProvider {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ListingProvider")
            .finish_non_exhaustive()
    }
}

impl Provider for ListingProvider {
    fn kind(&self) -> &'static str {
        "ollama"
    }

    fn base_url(&self) -> &str {
        "http://127.0.0.1:11434"
    }

    fn list_models(&self) -> Result<Vec<ListedModel>, LlmError> {
        Ok(self.listed.lock().unwrap().clone())
    }

    fn chat(&self, _request: &ChatRequest) -> Result<ChatReply, LlmError> {
        Err(LlmError::new("this fixture does not chat"))
    }
}

/// The step plan a workload proposal is made from.
fn step_plan() -> String {
    "{\"steps\": [{\"id\": \"write\", \"objective\": \"write the summary\", \
      \"acceptance\": [\"artifact.created\"]}]}"
        .to_string()
}

/// The operation plan for that step: one artifact, in the workspace.
fn artifact_plan(directory: &std::path::Path) -> String {
    // A JSON encoder, not a hand-built string: a Windows path contains backslashes that would
    // otherwise reach the plan as invalid escapes.
    serde_json::json!({
        "operations": [{
            "id": "write-report",
            "intent": "write the summary",
            "capability": "runtime.artifact",
            "external_effect": true,
            "input": format!(
                "directory={}\nname=summary.md\nbody=the figures",
                directory.display()
            ),
        }]
    })
    .to_string()
}

/// Create a directory the guarded placement accepts (it refuses a group-writable one).
fn guarded(path: &std::path::Path) -> std::path::PathBuf {
    std::fs::create_dir_all(path).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    path.to_path_buf()
}

/// Everything the acceptance run needs, on disk and in memory.
struct Fixture {
    profile: tempfile::TempDir,
    workspace: tempfile::TempDir,
}

impl Fixture {
    fn new() -> Self {
        Self {
            profile: tempfile::tempdir().unwrap(),
            workspace: tempfile::tempdir().unwrap(),
        }
    }

    /// A model over this profile, with one configured provider and one enabled local model.
    fn boot(&self) -> Model {
        let mut settings = Settings::default();
        settings.agent.model_catalog = ModelCatalog {
            connections: vec![ProviderConnection::new("local", "http://127.0.0.1:11434")],
            models: vec![ModelProfile {
                id: "tiny".into(),
                connection_id: "local".into(),
                model_id: "tiny:1b".into(),
                enabled: true,
                local: true,
                context_tokens: Some(8_192),
                capabilities: [Capability::Text].into_iter().collect(),
                ..ModelProfile::default()
            }],
            routes: vec![RoutingPreference {
                task: "chat".into(),
                model_ids: vec!["tiny".into()],
                ..RoutingPreference::default()
            }],
            ..ModelCatalog::default()
        };
        // The policy root is what the artifact placement is authorized inside.
        settings.agent.sandbox_roots = vec![self.workspace.path().display().to_string()];
        let locale_dir =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../rc-i18n/locales");
        let strings = rcommander::i18n::TranslatorStrings::discover(&locale_dir, "en");
        let mut model = Model::boot(
            settings,
            Box::new(strings),
            Location::local(self.workspace.path()),
            Location::local(self.workspace.path()),
        );
        model.config_dir_override = Some(self.profile.path().to_path_buf());
        model
    }

    fn journal(&self) -> Journal {
        Journal::in_profile(self.profile.path())
    }
}

/// Poll a predicate with a bound, returning false when it never became true.
fn wait_until(mut condition: impl FnMut() -> bool) -> bool {
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    while std::time::Instant::now() < deadline {
        if condition() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    condition()
}

/// Step 1–3: a provider is configured, its models are discovered, and one is selected.
#[test]
fn a_configured_provider_is_discovered_and_selected() {
    let fixture = Fixture::new();
    let mut model = fixture.boot();
    // The provider answers with a model the catalogue does not hold yet.
    model.ai_provider = Some(std::sync::Arc::new(ListingProvider {
        listed: Mutex::new(vec![ListedModel {
            id: "tiny:1b".into(),
            size: Some(4_700_000_000),
            digest: None,
            parameters: Some("1B".into()),
            capabilities: vec!["completion".into()],
            context_tokens: None,
        }]),
    }));
    assert_eq!(
        model.discover_models("local"),
        CommandOutcome::Ok,
        "discovery runs against the configured connection"
    );
    // Discovery records what it saw without overriding the owner's decisions.
    let catalogue = &model.settings.agent.model_catalog;
    assert_eq!(catalogue.models.len(), 1);
    assert!(
        catalogue.models[0].enabled,
        "the owner's enabled model is not switched off by a discovery run"
    );
    assert!(
        model.settings_dirty || model.status.contains("tiny"),
        "the run is reported and the settings change is pending: {}",
        model.status
    );
}

/// Steps 4–13: the whole workload sequence, including a reopen.
#[test]
fn a_workload_is_created_approved_executed_and_never_repeated() {
    let fixture = Fixture::new();
    let output = guarded(&fixture.workspace.path().join("out"));
    let mut model = fixture.boot();
    let backend = std::sync::Arc::new(ScriptedBackend::new(&[step_plan(), artifact_plan(&output)]));
    let calls = backend.clone();
    model.ai_backend = Some(backend);

    // 4. The owner describes the result they want.
    assert_eq!(model.open_new_workload(), CommandOutcome::Ok);
    let objective = "Write a summary of the workspace and save it as a file.";
    model.new_workload_state_mut().unwrap().objective = objective.to_string();
    model.propose_workload(objective).unwrap();
    assert!(
        wait_until(|| model.poll_workload_proposal()),
        "the proposal is prepared off the GUI thread"
    );
    let proposal = model
        .new_workload_state()
        .unwrap()
        .proposal
        .clone()
        .expect("a proposal");
    assert_eq!(proposal.original, objective);
    assert_eq!(proposal.steps.len(), 1);

    // 5. The owner accepts the assignment, and the durable record says exactly what was agreed.
    let id = model
        .create_workload(AssignmentDecision::Original, None)
        .expect("the workload is created");
    let stored: Workload = fixture.journal().load(&id).unwrap();
    assert_eq!(stored.objective, objective);
    let assignment = stored.assignment.clone().expect("the decision is recorded");
    assert_eq!(assignment.original, objective);
    assert_eq!(
        assignment.current().unwrap().decision,
        AssignmentDecision::Original
    );

    // 6. The owner starts it.
    model.dialogs.clear();
    model.start_workload(&id).expect("the workload starts");

    // 7. A consequential operation asks the owner before it happens.
    let asked = wait_until(|| {
        model.poll_workload_runs();
        model.workload_approvals().awaiting(&id)
    });
    if !asked {
        let status = model.workload_run_status(&id).cloned();
        panic!("the artifact operation is put to the owner; run status: {status:?}");
    }
    let (question, pending) = model
        .workload_approvals()
        .first()
        .map(|(id, pending)| (id, pending.clone()))
        .expect("a pending question");
    assert_eq!(pending.workload, id);
    assert_eq!(pending.request.capability, "runtime.artifact");
    assert_eq!(
        pending.request.target,
        output.join("summary.md").display().to_string()
    );
    // Nothing has been written yet: the question comes before the effect.
    assert!(!output.join("summary.md").exists());

    // 8–9. The owner approves, and the effect really happens once.
    assert_eq!(
        model.answer_workload_approval(question, ApprovalDecision::Approve(ApprovalScope::Once)),
        CommandOutcome::Ok
    );
    assert!(
        wait_until(|| {
            model.poll_workload_runs();
            model
                .workload_run_status(&id)
                .is_some_and(|status| status.stop.is_some())
        }),
        "the run ends"
    );
    assert_eq!(
        std::fs::read_to_string(output.join("summary.md")).unwrap(),
        "the figures"
    );

    // 10. The durable journal holds the evidence, not just the claim.
    let stored = fixture.journal().load(&id).unwrap();
    assert_eq!(stored.steps[0].state, StepState::Completed);
    assert!(
        stored.steps[0]
            .evidence
            .iter()
            .any(|evidence| evidence.criterion == "artifact.created"),
        "{:?}",
        stored.steps[0].evidence
    );
    assert_eq!(stored.steps[0].changed.len(), 1);
    assert!(stored.steps[0].changed[0].fingerprint.is_some());
    // One planning request for the proposal and one for the step: the plan was not re-asked.
    assert_eq!(calls.calls(), 2, "no duplicate planning");
    let written = std::fs::metadata(output.join("summary.md")).unwrap();
    let first_len = written.len();

    // 11. The application is closed and reopened on the same profile.
    drop(model);
    let mut reopened = fixture.boot();
    reopened.ai_backend = Some(std::sync::Arc::new(ScriptedBackend::new(&[])));

    // 12. The workload is visible and finished, and the operation is not offered again.
    let entry = reopened.workload_entry(&id).expect("the record survives");
    assert!(
        entry.finished(),
        "the reopened application sees it complete"
    );
    assert!(!entry.options.can_start, "finished work has nothing to run");
    assert!(
        !reopened.workload_approvals().awaiting(&id),
        "no question survives a restart that closed it"
    );

    // 13. Starting it again is refused rather than repeating the effect.
    assert!(
        reopened.start_workload(&id).is_err(),
        "a finished workload is not executed again"
    );
    assert_eq!(
        std::fs::metadata(output.join("summary.md")).unwrap().len(),
        first_len,
        "the artifact was written once"
    );
    assert_eq!(
        reopened.execute("cm_NewWorkload"),
        CommandOutcome::Ok,
        "the application is responsive after the reopened record"
    );
    assert!(matches!(
        reopened.dialogs.last(),
        Some(Dialog::NewWorkload(_))
    ));
}

/// A denial stops the work without writing anything, and the record says the owner decided.
#[test]
fn a_denied_operation_leaves_the_workspace_untouched_and_a_decision_on_record() {
    let fixture = Fixture::new();
    let output = guarded(&fixture.workspace.path().join("out"));
    let mut model = fixture.boot();
    model.ai_backend = Some(std::sync::Arc::new(ScriptedBackend::new(&[
        step_plan(),
        artifact_plan(&output),
    ])));
    let objective = "Write a summary and save it.";
    model.open_new_workload();
    model.new_workload_state_mut().unwrap().objective = objective.to_string();
    model.propose_workload(objective).unwrap();
    assert!(wait_until(|| model.poll_workload_proposal()));
    let id = model
        .create_workload(AssignmentDecision::AcceptedRevision, None)
        .unwrap();
    model.dialogs.clear();
    model.start_workload(&id).unwrap();
    assert!(wait_until(|| {
        model.poll_workload_runs();
        model.workload_approvals().awaiting(&id)
    }));
    let (question, _) = model
        .workload_approvals()
        .first()
        .map(|(id, pending)| (id, pending.clone()))
        .unwrap();
    model.answer_workload_approval(question, ApprovalDecision::Deny);
    assert!(wait_until(|| {
        model.poll_workload_runs();
        model
            .workload_run_status(&id)
            .is_some_and(|status| status.stop.is_some())
    }));
    assert!(!output.join("summary.md").exists(), "nothing was written");
    let stored = fixture.journal().load(&id).unwrap();
    assert_eq!(
        stored.steps[0].state,
        StepState::Pending,
        "the step is still runnable after a refusal"
    );
    let pause = stored.capacity_pause.expect("the decision is durable");
    assert!(
        pause
            .reason
            .detail
            .as_deref()
            .is_some_and(|detail| detail.contains("declined")),
        "{pause:?}"
    );
    // A pause a person caused is not resumed automatically by opening the application again.
    drop(model);
    let reopened = fixture.boot();
    let entry = reopened.workload_entry(&id).unwrap();
    assert!(entry.options.needs_owner_decision);
    assert!(!entry.options.can_hand_over);
}
