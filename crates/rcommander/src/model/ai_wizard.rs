//! Draft and worker state shared by guided AI configuration dialogs.

use super::{CommandOutcome, Dialog, Model};
use rc_core::providers::ProviderConnection;
use rc_llm::StreamControl;
use rc_runtime::ai_setup::{self, LocalSetupPlan, SetupConfirmation, SetupError};
use rc_runtime::model_verification::{self, VerificationError, VerificationTask};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

/// The two faults a worker task reports on its own, without the worker answering at all.
///
/// A caller's error type says what *its* work can go wrong with; these two are about the task
/// mechanism (the deadline passed, or the worker vanished), so they are converted into whichever
/// vocabulary the caller already uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaskFault {
    /// The deadline passed before the worker answered.
    TimedOut,
    /// The worker ended without sending a result.
    Interrupted,
}

impl From<TaskFault> for SetupError {
    fn from(fault: TaskFault) -> Self {
        match fault {
            TaskFault::TimedOut => SetupError::TimedOut,
            TaskFault::Interrupted => SetupError::TestFailed,
        }
    }
}

/// One unit of work on a worker thread, with a deadline and a cancel that reaches it.
///
/// The error type is the caller's, because a guided setup and a local service start fail in different
/// vocabularies; only [`TaskFault`] is added by the mechanism itself. The default keeps every existing
/// call site unchanged.
#[derive(Clone, Debug)]
pub struct WizardTask<T, E = SetupError>(Arc<Task<T, E>>);

#[derive(Debug)]
struct Task<T, E> {
    receiver: Mutex<mpsc::Receiver<Result<T, E>>>,
    control: StreamControl,
    deadline: Instant,
}

impl<T, E> Drop for Task<T, E> {
    fn drop(&mut self) {
        self.control.cancel();
    }
}

impl<T, E> PartialEq for WizardTask<T, E> {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl<T: Send + 'static, E: From<TaskFault> + Send + 'static> WizardTask<T, E> {
    pub fn start(
        timeout: Duration,
        run: impl FnOnce(&StreamControl) -> Result<T, E> + Send + 'static,
    ) -> Self {
        let (sender, receiver) = mpsc::channel();
        let control = StreamControl::default();
        let worker_control = control.clone();
        std::thread::spawn(move || {
            let _ = sender.send(run(&worker_control));
        });
        Self(Arc::new(Task {
            receiver: Mutex::new(receiver),
            control,
            deadline: Instant::now() + timeout,
        }))
    }
}

impl<T, E: From<TaskFault>> WizardTask<T, E> {
    /// Cancel the running worker through its shared transport/control flag.
    pub fn cancel(&self) {
        self.0.control.cancel();
    }

    pub fn poll(&self) -> Option<Result<T, E>> {
        let receiver = self
            .0
            .receiver
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        match receiver.try_recv() {
            Ok(result) => Some(result),
            Err(mpsc::TryRecvError::Disconnected) => Some(Err(E::from(TaskFault::Interrupted))),
            Err(mpsc::TryRecvError::Empty) if Instant::now() >= self.0.deadline => {
                self.0.control.cancel();
                Some(Err(E::from(TaskFault::TimedOut)))
            }
            Err(mpsc::TryRecvError::Empty) => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct QuickSetup {
    pub connection: ProviderConnection,
    pub page: SetupPage,
    pub models: Vec<rc_llm::Model>,
    pub selected: usize,
    pub error: Option<SetupError>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum SetupPage {
    Detect,
    Detecting(WizardTask<Vec<rc_llm::Model>>),
    Select,
    Verifying(VerificationTask<LocalSetupPlan, SetupError>),
    Review(Arc<LocalSetupPlan>),
    Applied,
}

impl QuickSetup {
    pub fn poll(&mut self, previous_model: &str) {
        match &self.page {
            SetupPage::Detecting(task) => match task.poll() {
                Some(Ok(models)) => {
                    self.selected = models
                        .iter()
                        .position(|model| model.id == previous_model)
                        .unwrap_or(0);
                    self.models = models;
                    self.page = SetupPage::Select;
                }
                Some(Err(error)) => {
                    self.error = Some(error);
                    self.page = SetupPage::Detect;
                }
                None => {}
            },
            SetupPage::Verifying(task) => match task.poll() {
                Some(Ok(plan)) => self.page = SetupPage::Review(Arc::new(plan)),
                Some(Err(error)) => {
                    self.error = Some(error);
                    self.page = SetupPage::Select;
                }
                None => {}
            },
            _ => {}
        }
    }

    pub fn back(&mut self) {
        self.error = None;
        self.page = match self.page {
            SetupPage::Select | SetupPage::Detecting(_) => SetupPage::Detect,
            SetupPage::Review(_) | SetupPage::Verifying(_) => SetupPage::Select,
            SetupPage::Detect | SetupPage::Applied => return,
        };
    }
}

impl Model {
    pub fn open_quick_ai_setup(&mut self) -> CommandOutcome {
        self.open_dialog(Dialog::QuickAiSetup(QuickSetup {
            connection: ai_setup::local_connection(&self.settings.agent),
            page: SetupPage::Detect,
            models: Vec::new(),
            selected: 0,
            error: None,
        }));
        CommandOutcome::Ok
    }

    pub fn advance_quick_setup(&mut self, setup: &mut QuickSetup) {
        let confirm_connection = setup.error == Some(SetupError::DisabledConnection);
        let confirm_model = matches!(
            setup.error,
            Some(SetupError::Disabled | SetupError::RemoteBinding)
        );
        let wait = super::ai::response_wait(self.settings.agent.response_wait_seconds);
        setup.error = None;
        let provider = self.ai_provider.clone().unwrap_or_else(|| {
            self.build_connection_provider(
                &setup.connection,
                model_verification::METADATA_TIMEOUT,
                Some(wait),
            )
        });
        match &setup.page {
            SetupPage::Detect => {
                setup.page =
                    SetupPage::Detecting(WizardTask::start(Duration::from_secs(8), move |_| {
                        ai_setup::discover(provider.as_ref())
                    }));
            }
            SetupPage::Select => {
                let Some(selected) = setup.models.get(setup.selected).cloned() else {
                    return;
                };
                if self.chat_is_running()
                    || self.is_testing_model()
                    || self.verification_gate.is_busy()
                {
                    setup.error = Some(VerificationError::Busy.into());
                    return;
                }
                let Ok(ledger) = self.load_quota_ledger() else {
                    setup.error = Some(SetupError::LedgerUnavailable);
                    return;
                };
                let catalogue = self.settings.agent.model_catalog.clone();
                let task = self.verification_gate.start(wait, move |run| {
                    let mut ledger = ledger.try_lock().map_err(|_| VerificationError::Busy)?;
                    let confirmation = if confirm_connection {
                        SetupConfirmation::Connection
                    } else if confirm_model {
                        SetupConfirmation::Model
                    } else {
                        SetupConfirmation::None
                    };
                    ai_setup::verify_with_progress(
                        provider.as_ref(),
                        &catalogue,
                        &selected,
                        &mut ledger,
                        chrono::Local::now().timestamp(),
                        confirmation,
                        run,
                    )
                });
                match task {
                    Ok(task) => setup.page = SetupPage::Verifying(task),
                    Err(error) => setup.error = Some(error.into()),
                }
            }
            _ => {}
        }
    }

    pub fn apply_quick_setup(&mut self, setup: &mut QuickSetup) {
        let SetupPage::Review(plan) = &setup.page else {
            return;
        };
        match plan.apply(&mut self.settings.agent) {
            Ok(()) => {
                self.mark_settings_dirty();
                setup.page = SetupPage::Applied;
            }
            Err(error) => {
                setup.error = Some(error);
                setup.page = SetupPage::Select;
            }
        }
    }
}
