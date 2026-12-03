//! Recoverable workload state: a step is journaled before it runs and after it is verified.
//!
//! This is not a second checkpoint engine. It extends the contract the application already
//! keeps in `model::checkpoint` — a versioned record, written through a temporary file and
//! an atomic rename, then read back before it is trusted — to the state a *workload* needs
//! when the process, the provider or the inference quota disappears mid-step.
//!
//! The rules are deliberately severe, because a model may stop at any moment and nothing
//! here may depend on it producing a final summary:
//!
//! * a step may not begin unless its pre-execution record is durably readable;
//! * a step may not become [`StepState::Completed`] without acceptance evidence;
//! * a step that started and has no recorded end is never replayed blindly — it is
//!   classified, and an unknown outcome asks the human.
//!
//! Records never hold credentials. A provider is named by its binding label only, so a
//! workload can be resumed under another authorized provider without carrying a secret
//! from the first one.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Schema version of the on-disk workload record.
pub const SCHEMA_VERSION: u32 = 1;

/// Where one step stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepState {
    /// Known, not yet prepared.
    Pending,
    /// Its pre-execution record was persisted; it has not started.
    Prepared,
    /// It started. The process may die here, which is why this state exists at all.
    Running,
    /// The effect happened and its evidence is being checked.
    Verifying,
    /// Verified, with its post-execution record persisted.
    Completed,
    /// It started and no end was recorded.
    Interrupted,
    /// It ended in a failure that is recorded.
    Failed,
    /// It cannot proceed: a dependency, an authorization or a resource is missing.
    Blocked,
}

impl StepState {
    /// The stable name used in records and tests.
    pub fn name(self) -> &'static str {
        match self {
            StepState::Pending => "pending",
            StepState::Prepared => "prepared",
            StepState::Running => "running",
            StepState::Verifying => "verifying",
            StepState::Completed => "completed",
            StepState::Interrupted => "interrupted",
            StepState::Failed => "failed",
            StepState::Blocked => "blocked",
        }
    }

    /// True when the step is over, whatever the outcome.
    pub fn is_terminal(self) -> bool {
        matches!(self, StepState::Completed | StepState::Failed)
    }

    /// True when the step was started and has no recorded end.
    pub fn is_unfinished(self) -> bool {
        matches!(self, StepState::Running | StepState::Verifying)
    }
}

/// A versioned specification of what a step is supposed to do.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepSpec {
    /// Stable step identifier, unique inside its workload.
    pub id: String,
    /// Version of the specification itself, so a resume can tell it changed.
    pub spec_version: u32,
    /// What the step is for, in the owner's words.
    pub objective: String,
    /// How completion is judged. An empty list means the step can never complete.
    pub acceptance: Vec<String>,
    /// Steps that must be [`StepState::Completed`] first.
    pub dependencies: Vec<String>,
    /// Source and artifact references the step consumes.
    pub inputs: Vec<String>,
    /// Authorization references that apply, by name — never the grant itself.
    pub authorization: Vec<String>,
    /// What the step is expected to change or publish.
    pub expected_effects: Vec<String>,
    /// How a human picks it up if the process dies, when there is a way.
    pub recovery: Option<String>,
}

impl StepSpec {
    /// A step with the minimum a caller must decide.
    pub fn new(id: impl Into<String>, objective: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            spec_version: 1,
            objective: objective.into(),
            acceptance: Vec::new(),
            dependencies: Vec::new(),
            inputs: Vec::new(),
            authorization: Vec::new(),
            expected_effects: Vec::new(),
            recovery: None,
        }
    }

    /// Record one acceptance criterion.
    pub fn accepting(mut self, criterion: impl Into<String>) -> Self {
        self.acceptance.push(criterion.into());
        self
    }

    /// Depend on another step.
    pub fn after(mut self, step: impl Into<String>) -> Self {
        self.dependencies.push(step.into());
        self
    }

    /// Record an authorization this step relies on.
    pub fn authorized_by(mut self, reference: impl Into<String>) -> Self {
        self.authorization.push(reference.into());
        self
    }
}

/// One artifact a step changed, by reference rather than by copy.
///
/// A reference is not a backup: a fingerprint proves what was there, not that it can be
/// restored. Recovery material lives in the artifact store, and this only points at it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangedArtifact {
    pub reference: String,
    /// Content fingerprint after the change, when it is known.
    pub fingerprint: Option<String>,
    /// Where the pre-change copy is kept, when one was taken.
    pub recovery: Option<String>,
}

/// The recorded state of one step.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepRecord {
    pub spec: StepSpec,
    pub state: StepState,
    /// The provider label this step was prepared under. Never a credential.
    pub provider: Option<String>,
    pub prepared: Option<i64>,
    pub started: Option<i64>,
    pub finished: Option<i64>,
    pub outcome: Option<String>,
    pub evidence: Vec<String>,
    pub limitations: Vec<String>,
    pub errors: Vec<String>,
    pub changed: Vec<ChangedArtifact>,
    /// The step that should run next once this one is done, when the caller knows.
    pub next: Option<String>,
}

impl StepRecord {
    fn new(spec: StepSpec) -> Self {
        Self {
            spec,
            state: StepState::Pending,
            provider: None,
            prepared: None,
            started: None,
            finished: None,
            outcome: None,
            evidence: Vec::new(),
            limitations: Vec::new(),
            errors: Vec::new(),
            changed: Vec::new(),
            next: None,
        }
    }
}

/// How a started-but-unfinished step is classified on resume.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Recovery {
    /// Its effect is recorded as observed: it can be marked complete after verification.
    ExecutedAndVerified { step: String },
    /// It ran and produced evidence that was never recorded.
    ExecutedUnverified { step: String, evidence: Vec<String> },
    /// It started and nothing says what happened. Never replayed automatically.
    Unknown { step: String },
    /// It never left `Prepared`, so it certainly did not execute.
    NotExecuted { step: String },
}

impl Recovery {
    /// The step this classification is about.
    pub fn step(&self) -> &str {
        match self {
            Recovery::ExecutedAndVerified { step }
            | Recovery::ExecutedUnverified { step, .. }
            | Recovery::Unknown { step }
            | Recovery::NotExecuted { step } => step,
        }
    }

    /// True when only a human can decide what to do next.
    pub fn needs_human(&self) -> bool {
        matches!(
            self,
            Recovery::Unknown { .. } | Recovery::ExecutedUnverified { .. }
        )
    }
}

/// One workload: an ordered set of steps with a shared objective.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Workload {
    pub version: u32,
    pub id: String,
    pub objective: String,
    /// The provider label the workload was last prepared under. A label, never a secret.
    pub provider: Option<String>,
    pub steps: Vec<StepRecord>,
    pub updated: i64,
}

impl Workload {
    /// A workload with no steps yet.
    pub fn new(id: impl Into<String>, objective: impl Into<String>, now: i64) -> Self {
        Self {
            version: SCHEMA_VERSION,
            id: id.into(),
            objective: objective.into(),
            provider: None,
            steps: Vec::new(),
            updated: now,
        }
    }

    /// The record for one step.
    pub fn step(&self, id: &str) -> Option<&StepRecord> {
        self.steps.iter().find(|step| step.spec.id == id)
    }

    /// The record for one step, mutably.
    pub fn step_mut(&mut self, id: &str) -> Option<&mut StepRecord> {
        self.steps.iter_mut().find(|step| step.spec.id == id)
    }

    /// The first step that is ready to run.
    ///
    /// A step is ready when it is `Pending`, every dependency is `Completed`, and it has an
    /// acceptance criterion — a step nobody can judge is not ready, it is unfinished work.
    pub fn next_ready(&self) -> Option<&StepSpec> {
        self.steps
            .iter()
            .find(|step| {
                step.state == StepState::Pending
                    && !step.spec.acceptance.is_empty()
                    && step.spec.dependencies.iter().all(|dependency| {
                        self.step(dependency)
                            .is_some_and(|step| step.state == StepState::Completed)
                    })
            })
            .map(|step| &step.spec)
    }

    /// Classify every step that was started and never finished.
    ///
    /// Nothing is replayed here. This answers "what might have happened" so a caller can
    /// reconcile against the real filesystem or service, or ask the human.
    pub fn recover(&self) -> Vec<Recovery> {
        self.steps
            .iter()
            .filter(|step| step.state.is_unfinished())
            .map(|step| {
                if step.evidence.is_empty() {
                    Recovery::Unknown {
                        step: step.spec.id.clone(),
                    }
                } else {
                    Recovery::ExecutedUnverified {
                        step: step.spec.id.clone(),
                        evidence: step.evidence.clone(),
                    }
                }
            })
            .chain(
                self.steps
                    .iter()
                    .filter(|step| step.state == StepState::Prepared)
                    .map(|step| Recovery::NotExecuted {
                        step: step.spec.id.clone(),
                    }),
            )
            .collect()
    }

    /// True when every step finished successfully.
    pub fn complete(&self) -> bool {
        !self.steps.is_empty()
            && self
                .steps
                .iter()
                .all(|step| step.state == StepState::Completed)
    }
}

/// Why a state change was refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WorkloadError {
    /// The record could not be persisted, so the step must not start.
    NotPersisted(String),
    /// The record on disk could not be read back.
    Unreadable(String),
    /// No such step.
    UnknownStep(String),
    /// The step is not in a state from which that change makes sense.
    WrongState {
        step: String,
        state: &'static str,
        wanted: &'static str,
    },
    /// The step cannot complete without acceptance evidence.
    NoEvidence(String),
    /// A dependency is not completed.
    Dependency(String),
    /// The step has no acceptance criterion, so completion cannot be judged.
    NoAcceptance(String),
    /// The record on disk is a newer schema than this build understands.
    NewerSchema(u32),
}

impl std::fmt::Display for WorkloadError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            WorkloadError::NotPersisted(reason) => {
                write!(formatter, "workload.not_persisted: {reason}")
            }
            WorkloadError::Unreadable(reason) => write!(formatter, "workload.unreadable: {reason}"),
            WorkloadError::UnknownStep(step) => write!(formatter, "workload.unknown_step: {step}"),
            WorkloadError::WrongState {
                step,
                state,
                wanted,
            } => write!(
                formatter,
                "workload.wrong_state: {step} is {state}, expected {wanted}"
            ),
            WorkloadError::NoEvidence(step) => write!(formatter, "workload.no_evidence: {step}"),
            WorkloadError::Dependency(dependency) => {
                write!(formatter, "workload.dependency: {dependency}")
            }
            WorkloadError::NoAcceptance(step) => {
                write!(formatter, "workload.no_acceptance: {step}")
            }
            WorkloadError::NewerSchema(version) => {
                write!(formatter, "workload.newer_schema: {version}")
            }
        }
    }
}

impl std::error::Error for WorkloadError {}

/// The directory that holds workload records.
///
/// One file per workload, written through a temporary file and an atomic rename, then read
/// back. The pattern is the one `model::checkpoint` already uses for the same reason: a
/// half-written record that looks valid is worse than no record.
#[derive(Clone, Debug)]
pub struct Journal {
    directory: PathBuf,
}

impl Journal {
    /// Use `<profile>/workloads`.
    pub fn in_profile(config_directory: &Path) -> Self {
        Self {
            directory: config_directory.join("workloads"),
        }
    }

    /// Use an exact directory, which the caller already authorized.
    pub fn at(directory: PathBuf) -> Self {
        Self { directory }
    }

    pub fn directory(&self) -> &Path {
        &self.directory
    }

    fn path_for(&self, id: &str) -> PathBuf {
        self.directory.join(format!("{}.json", safe_id(id)))
    }

    /// Persist the record, then read it back and prove it round-trips.
    pub fn save(&self, workload: &mut Workload, now: i64) -> Result<(), WorkloadError> {
        workload.updated = now;
        let path = self.path_for(&workload.id);
        let text = serde_json::to_string_pretty(workload)
            .map_err(|error| WorkloadError::NotPersisted(error.to_string()))?;
        std::fs::create_dir_all(&self.directory)
            .map_err(|error| WorkloadError::NotPersisted(error.to_string()))?;
        let temporary = path.with_extension("json.tmp");
        std::fs::write(&temporary, text.as_bytes())
            .map_err(|error| WorkloadError::NotPersisted(error.to_string()))?;
        std::fs::rename(&temporary, &path)
            .map_err(|error| WorkloadError::NotPersisted(error.to_string()))?;
        // Durability of the *entry*, not only the bytes, in the same spirit as staged
        // placement. A failure here is reported rather than assumed.
        crate::staged_output::sync_directory(&self.directory);
        let read_back = std::fs::read_to_string(&path)
            .map_err(|error| WorkloadError::Unreadable(error.to_string()))?;
        if read_back != text {
            return Err(WorkloadError::Unreadable(
                "workload.record_did_not_round_trip".into(),
            ));
        }
        Ok(())
    }

    /// Read one workload.
    pub fn load(&self, id: &str) -> Result<Workload, WorkloadError> {
        let path = self.path_for(id);
        let text = std::fs::read_to_string(&path)
            .map_err(|error| WorkloadError::Unreadable(error.to_string()))?;
        let workload: Workload = serde_json::from_str(&text)
            .map_err(|error| WorkloadError::Unreadable(error.to_string()))?;
        if workload.version > SCHEMA_VERSION {
            return Err(WorkloadError::NewerSchema(workload.version));
        }
        Ok(workload)
    }

    /// Every workload id the journal holds.
    pub fn ids(&self) -> Vec<String> {
        let Ok(read) = std::fs::read_dir(&self.directory) else {
            return Vec::new();
        };
        let mut ids: Vec<String> = read
            .filter_map(Result::ok)
            .filter(|entry| {
                entry
                    .path()
                    .extension()
                    .is_some_and(|extension| extension == "json")
            })
            .filter_map(|entry| {
                entry
                    .path()
                    .file_stem()
                    .map(|stem| stem.to_string_lossy().into_owned())
            })
            .collect();
        ids.sort();
        ids
    }
}

/// A workload plus the journal that must record every transition before it happens.
pub struct Session<'a> {
    workload: &'a mut Workload,
    journal: &'a Journal,
    now: i64,
}

impl<'a> Session<'a> {
    /// Start working on a workload.
    pub fn new(workload: &'a mut Workload, journal: &'a Journal, now: i64) -> Self {
        Self {
            workload,
            journal,
            now,
        }
    }

    /// Add a step the caller has decided on.
    pub fn add(&mut self, spec: StepSpec) -> Result<(), WorkloadError> {
        if self.workload.step(&spec.id).is_some() {
            return Err(WorkloadError::WrongState {
                step: spec.id,
                state: "already present",
                wanted: "a new step",
            });
        }
        self.transact(|workload| {
            workload.steps.push(StepRecord::new(spec));
            Ok(())
        })
    }

    /// Apply a change and persist it, or leave the workload exactly as it was.
    ///
    /// A transition that cannot be recorded has not happened: keeping it in memory would
    /// let a later step build on a state the journal never saw.
    fn transact<T>(
        &mut self,
        change: impl FnOnce(&mut Workload) -> Result<T, WorkloadError>,
    ) -> Result<T, WorkloadError> {
        let snapshot = self.workload.clone();
        let outcome = change(self.workload);
        match outcome {
            Ok(value) => match self.persist() {
                Ok(()) => Ok(value),
                Err(error) => {
                    *self.workload = snapshot;
                    Err(error)
                }
            },
            Err(error) => {
                *self.workload = snapshot;
                Err(error)
            }
        }
    }

    /// Persist, or refuse to go on.
    fn persist(&mut self) -> Result<(), WorkloadError> {
        self.journal
            .save(self.workload, self.now)
            .map_err(|error| match error {
                WorkloadError::NotPersisted(reason) => WorkloadError::NotPersisted(reason),
                other => other,
            })
    }

    /// Record the intent to run a step. Returns only when the record is durably readable.
    pub fn prepare(&mut self, id: &str, provider: &str, now: i64) -> Result<(), WorkloadError> {
        self.now = now;
        let record = self
            .workload
            .step(id)
            .ok_or_else(|| WorkloadError::UnknownStep(id.to_string()))?;
        if record.state != StepState::Pending {
            return Err(WorkloadError::WrongState {
                step: id.to_string(),
                state: record.state.name(),
                wanted: "pending",
            });
        }
        if record.spec.acceptance.is_empty() {
            return Err(WorkloadError::NoAcceptance(id.to_string()));
        }
        for dependency in &record.spec.dependencies {
            let met = self
                .workload
                .step(dependency)
                .is_some_and(|step| step.state == StepState::Completed);
            if !met {
                return Err(WorkloadError::Dependency(dependency.clone()));
            }
        }
        let record = self
            .workload
            .step_mut(id)
            .ok_or_else(|| WorkloadError::UnknownStep(id.to_string()))?;
        record.state = StepState::Prepared;
        record.provider = Some(provider.to_string());
        record.prepared = Some(now);
        // A provider label is a label: the record must never carry a credential. The
        // quickest honest check is that nothing here can accept one.
        self.workload.provider = Some(provider.to_string());
        self.persist()?;
        Ok(())
    }

    /// Mark a prepared step as started.
    pub fn begin(&mut self, id: &str, now: i64) -> Result<(), WorkloadError> {
        self.now = now;
        let record = self
            .workload
            .step_mut(id)
            .ok_or_else(|| WorkloadError::UnknownStep(id.to_string()))?;
        if record.state != StepState::Prepared {
            return Err(WorkloadError::WrongState {
                step: id.to_string(),
                state: record.state.name(),
                wanted: "prepared",
            });
        }
        record.state = StepState::Running;
        record.started = Some(now);
        self.persist()
    }

    /// Record that the effect happened and its evidence is being checked.
    pub fn verifying(&mut self, id: &str, evidence: Vec<String>) -> Result<(), WorkloadError> {
        let record = self
            .workload
            .step_mut(id)
            .ok_or_else(|| WorkloadError::UnknownStep(id.to_string()))?;
        if record.state != StepState::Running {
            return Err(WorkloadError::WrongState {
                step: id.to_string(),
                state: record.state.name(),
                wanted: "running",
            });
        }
        record.state = StepState::Verifying;
        record.evidence.extend(evidence);
        self.persist()
    }

    /// Record a verified completion.
    ///
    /// Refused without evidence: a step is not completed because someone said so.
    pub fn complete(
        &mut self,
        id: &str,
        outcome: &str,
        evidence: Vec<String>,
        changed: Vec<ChangedArtifact>,
        limitations: Vec<String>,
        now: i64,
    ) -> Result<(), WorkloadError> {
        self.now = now;
        let record = self
            .workload
            .step_mut(id)
            .ok_or_else(|| WorkloadError::UnknownStep(id.to_string()))?;
        if record.state != StepState::Verifying && record.state != StepState::Running {
            return Err(WorkloadError::WrongState {
                step: id.to_string(),
                state: record.state.name(),
                wanted: "verifying",
            });
        }
        record.evidence.extend(evidence);
        if record.evidence.is_empty() {
            return Err(WorkloadError::NoEvidence(id.to_string()));
        }
        record.state = StepState::Completed;
        record.outcome = Some(outcome.to_string());
        record.changed.extend(changed);
        record.limitations.extend(limitations);
        record.finished = Some(now);
        self.persist()
    }

    /// Record a failure.
    pub fn fail(&mut self, id: &str, error: &str, now: i64) -> Result<(), WorkloadError> {
        self.now = now;
        let record = self
            .workload
            .step_mut(id)
            .ok_or_else(|| WorkloadError::UnknownStep(id.to_string()))?;
        if record.state.is_terminal() {
            return Err(WorkloadError::WrongState {
                step: id.to_string(),
                state: record.state.name(),
                wanted: "unfinished",
            });
        }
        record.state = StepState::Failed;
        record.errors.push(error.to_string());
        record.finished = Some(now);
        self.persist()
    }

    /// Mark every started-but-unfinished step as interrupted.
    ///
    /// This is what a resume does first, so later transitions cannot accidentally treat an
    /// abandoned step as still running.
    pub fn interrupt(&mut self, now: i64) -> Result<Vec<String>, WorkloadError> {
        self.now = now;
        let mut interrupted = Vec::new();
        for record in &mut self.workload.steps {
            if record.state.is_unfinished() {
                record.state = StepState::Interrupted;
                interrupted.push(record.spec.id.clone());
            }
        }
        if !interrupted.is_empty() {
            self.persist()?;
        }
        Ok(interrupted)
    }

    /// Re-point a workload at another provider without carrying the old one's credentials.
    ///
    /// The caller is responsible for re-checking privacy, capabilities and authorization;
    /// this only records the new label and refuses to invent one.
    pub fn resume_with(&mut self, provider: &str, now: i64) -> Result<(), WorkloadError> {
        self.now = now;
        if provider.trim().is_empty() {
            return Err(WorkloadError::NotPersisted(
                "workload.provider_required".into(),
            ));
        }
        for record in &mut self.workload.steps {
            if record.state == StepState::Prepared || record.state == StepState::Interrupted {
                record.provider = Some(provider.to_string());
            }
        }
        self.workload.provider = Some(provider.to_string());
        self.persist()
    }

    /// The workload as it stands now.
    pub fn workload(&self) -> &Workload {
        self.workload
    }
}

/// A file-name-safe workload id.
fn safe_id(id: &str) -> String {
    let cleaned: String = id
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.') {
                character
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = cleaned.trim_matches('.').to_string();
    if trimmed.is_empty() {
        "workload".to_string()
    } else {
        trimmed.chars().take(96).collect()
    }
}

/// Counts per state, for a status surface.
pub fn state_counts(workload: &Workload) -> BTreeMap<&'static str, usize> {
    let mut counts = BTreeMap::new();
    for step in &workload.steps {
        *counts.entry(step.state.name()).or_insert(0) += 1;
    }
    counts
}

#[cfg(test)]
mod tests {
    use super::*;

    fn journal() -> (tempfile::TempDir, Journal) {
        let profile = tempfile::tempdir().unwrap();
        let journal = Journal::in_profile(profile.path());
        (profile, journal)
    }

    fn spec(id: &str) -> StepSpec {
        StepSpec::new(id, "do the thing").accepting("the thing is observable")
    }

    #[test]
    fn a_step_cannot_start_without_a_durable_pre_record() {
        let (profile, journal) = journal();
        let mut workload = Workload::new("w1", "objective", 100);
        // A journal whose directory cannot be created: its parent is a file.
        let blocker = profile.path().join("blocked");
        std::fs::write(&blocker, b"not a directory").unwrap();
        let broken = Journal::at(blocker.join("workloads"));
        let mut session = Session::new(&mut workload, &broken, 100);
        session.add(spec("a")).unwrap_err();
        // Nothing was recorded and nothing pretends to be prepared.
        assert!(journal.load("w1").is_err());
        assert_eq!(workload.steps.len(), 0);
    }

    #[test]
    fn the_lifecycle_is_recorded_before_and_after_each_transition() {
        let (_profile, journal) = journal();
        let mut workload = Workload::new("w1", "objective", 100);
        let mut session = Session::new(&mut workload, &journal, 100);
        session.add(spec("a")).unwrap();
        // The record exists on disk as soon as the step does.
        let on_disk = journal.load("w1").unwrap();
        assert_eq!(on_disk.step("a").unwrap().state, StepState::Pending);

        session.prepare("a", "provider:one", 110).unwrap();
        let on_disk = journal.load("w1").unwrap();
        assert_eq!(on_disk.step("a").unwrap().state, StepState::Prepared);
        assert_eq!(
            on_disk.step("a").unwrap().provider.as_deref(),
            Some("provider:one")
        );
        assert_eq!(on_disk.step("a").unwrap().prepared, Some(110));

        session.begin("a", 120).unwrap();
        assert_eq!(
            journal.load("w1").unwrap().step("a").unwrap().state,
            StepState::Running
        );
        session.verifying("a", vec!["observed".into()]).unwrap();
        session
            .complete("a", "done", vec![], Vec::new(), Vec::new(), 130)
            .unwrap();
        let on_disk = journal.load("w1").unwrap();
        let step = on_disk.step("a").unwrap();
        assert_eq!(step.state, StepState::Completed);
        assert_eq!(step.outcome.as_deref(), Some("done"));
        assert_eq!(step.finished, Some(130));
        assert!(on_disk.complete());
    }

    #[test]
    fn a_step_without_acceptance_or_evidence_is_refused() {
        let (_profile, journal) = journal();
        let mut workload = Workload::new("w1", "objective", 100);
        let mut session = Session::new(&mut workload, &journal, 100);
        let mut unjudgeable = StepSpec::new("a", "do the thing");
        unjudgeable.acceptance.clear();
        session.add(unjudgeable).unwrap();
        assert_eq!(
            session.prepare("a", "p", 110).unwrap_err(),
            WorkloadError::NoAcceptance("a".into())
        );
        // A step with acceptance but no evidence still cannot complete.
        let mut workload = Workload::new("w2", "objective", 100);
        let mut session = Session::new(&mut workload, &journal, 100);
        session.add(spec("a")).unwrap();
        session.prepare("a", "p", 110).unwrap();
        session.begin("a", 120).unwrap();
        assert_eq!(
            session
                .complete("a", "done", Vec::new(), Vec::new(), Vec::new(), 130)
                .unwrap_err(),
            WorkloadError::NoEvidence("a".into())
        );
        assert_eq!(
            journal.load("w2").unwrap().step("a").unwrap().state,
            StepState::Running,
            "a refused completion must not advance the state"
        );
    }

    #[test]
    fn a_dependency_must_be_completed_first() {
        let (_profile, journal) = journal();
        let mut workload = Workload::new("w1", "objective", 100);
        let mut session = Session::new(&mut workload, &journal, 100);
        session.add(spec("a")).unwrap();
        session.add(spec("b").after("a")).unwrap();
        assert_eq!(
            session.prepare("b", "p", 110).unwrap_err(),
            WorkloadError::Dependency("a".into())
        );
        assert_eq!(
            session.workload().next_ready().map(|s| s.id.as_str()),
            Some("a")
        );
        session.prepare("a", "p", 110).unwrap();
        session.begin("a", 120).unwrap();
        session
            .complete(
                "a",
                "done",
                vec!["evidence".into()],
                Vec::new(),
                Vec::new(),
                130,
            )
            .unwrap();
        assert_eq!(
            session.workload().next_ready().map(|s| s.id.as_str()),
            Some("b")
        );
        assert!(session.prepare("b", "p", 140).is_ok());
    }

    #[test]
    fn an_interrupted_step_is_classified_and_never_replayed_blindly() {
        let (_profile, journal) = journal();
        let mut workload = Workload::new("w1", "objective", 100);
        let mut session = Session::new(&mut workload, &journal, 100);
        session.add(spec("a")).unwrap();
        session.add(spec("b")).unwrap();
        session.prepare("a", "p", 110).unwrap();
        session.begin("a", 120).unwrap();
        session.prepare("b", "p", 110).unwrap();
        let _ = session.workload();
        // The process dies here: the session simply stops being used, and a fresh read of
        // the journal is what a resume sees.
        let mut resumed = journal.load("w1").unwrap();
        let recoveries = resumed.recover();
        assert!(recoveries.iter().any(|recovery| matches!(
            recovery,
            Recovery::Unknown { step } if step == "a"
        )));
        assert!(recoveries.iter().any(|recovery| matches!(
            recovery,
            Recovery::NotExecuted { step } if step == "b"
        )));
        assert!(
            recoveries.iter().filter(|r| r.needs_human()).count() >= 1,
            "an unknown outcome must ask the human"
        );
        // The resume marks them interrupted rather than leaving them running.
        let mut session = Session::new(&mut resumed, &journal, 200);
        let interrupted = session.interrupt(200).unwrap();
        assert_eq!(interrupted, ["a"]);
        assert_eq!(
            journal.load("w1").unwrap().step("a").unwrap().state,
            StepState::Interrupted
        );
        assert_eq!(
            journal.load("w1").unwrap().step("b").unwrap().state,
            StepState::Prepared,
            "a step that certainly did not run is not called interrupted"
        );
    }

    #[test]
    fn a_workload_resumes_under_another_provider_without_its_credentials() {
        let (_profile, journal) = journal();
        let mut workload = Workload::new("w1", "objective", 100);
        let mut session = Session::new(&mut workload, &journal, 100);
        session.add(spec("a")).unwrap();
        session.prepare("a", "local:small", 110).unwrap();
        session.begin("a", 120).unwrap();
        let mut resumed = journal.load("w1").unwrap();
        let mut session = Session::new(&mut resumed, &journal, 200);
        session.interrupt(200).unwrap();
        session.resume_with("remote:large", 210).unwrap();
        let on_disk = journal.load("w1").unwrap();
        assert_eq!(on_disk.provider.as_deref(), Some("remote:large"));
        // The record holds a label and nothing that could be a secret.
        let text = std::fs::read_to_string(journal.directory().join("w1.json")).unwrap();
        for forbidden in ["api_key", "apikey", "token", "password", "secret", "bearer"] {
            assert!(
                !text.to_ascii_lowercase().contains(forbidden),
                "a workload record must not carry {forbidden}: {text}"
            );
        }
        assert!(session.resume_with("  ", 220).is_err());
    }

    #[test]
    fn a_newer_record_is_refused_instead_of_misread() {
        let (_profile, journal) = journal();
        let mut workload = Workload::new("w1", "objective", 100);
        workload.version = SCHEMA_VERSION + 1;
        std::fs::create_dir_all(journal.directory()).unwrap();
        std::fs::write(
            journal.directory().join("w1.json"),
            serde_json::to_string(&workload).unwrap(),
        )
        .unwrap();
        assert_eq!(
            journal.load("w1").unwrap_err(),
            WorkloadError::NewerSchema(SCHEMA_VERSION + 1)
        );
    }

    #[test]
    fn a_damaged_record_is_unreadable_rather_than_half_trusted() {
        let (_profile, journal) = journal();
        std::fs::create_dir_all(journal.directory()).unwrap();
        std::fs::write(journal.directory().join("w1.json"), b"{\"version\":1").unwrap();
        assert!(matches!(
            journal.load("w1"),
            Err(WorkloadError::Unreadable(_))
        ));
        assert_eq!(journal.ids(), ["w1"]);
    }

    #[test]
    fn an_identifier_cannot_become_a_path() {
        let (_profile, journal) = journal();
        let mut workload = Workload::new("../../escape", "objective", 100);
        let mut session = Session::new(&mut workload, &journal, 100);
        session.add(spec("a")).unwrap();
        // The identifier keeps its meaning in memory but cannot escape the directory:
        // separators are replaced, so exactly one file appears and nothing above it does.
        assert_eq!(journal.ids().len(), 1);
        let only = journal.ids().into_iter().next().unwrap();
        assert!(!only.contains('/') && !only.contains('\\'), "{only}");
        assert!(journal.load("../../escape").is_ok());
        assert_eq!(journal.load("../../escape").unwrap().id, "../../escape");
        assert!(
            !journal
                .directory()
                .parent()
                .unwrap()
                .join("escape.json")
                .exists()
        );
    }

    #[test]
    fn state_counts_describe_the_workload() {
        let (_profile, journal) = journal();
        let mut workload = Workload::new("w1", "objective", 100);
        let mut session = Session::new(&mut workload, &journal, 100);
        session.add(spec("a")).unwrap();
        session.add(spec("b")).unwrap();
        session.prepare("a", "p", 110).unwrap();
        let counts = state_counts(session.workload());
        assert_eq!(counts.get("prepared"), Some(&1));
        assert_eq!(counts.get("pending"), Some(&1));
    }
}
