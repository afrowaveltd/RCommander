//! Draft and worker state shared by guided AI configuration dialogs.

use super::{CommandOutcome, Dialog, Model};
use rc_core::providers::ProviderConnection;
use rc_llm::{OllamaProvider, StreamControl};
use rc_runtime::ai_setup::{self, LocalSetupPlan, SetupConfirmation, SetupError};
use rc_runtime::model_verification::{self, VerificationError, VerificationTask};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

#[derive(Clone, Debug)]
pub struct WizardTask<T>(Arc<Task<T>>);

#[derive(Debug)]
struct Task<T> {
    receiver: Mutex<mpsc::Receiver<Result<T, SetupError>>>,
    control: StreamControl,
    deadline: Instant,
}

impl<T> Drop for Task<T> {
    fn drop(&mut self) {
        self.control.cancel();
    }
}

impl<T> PartialEq for WizardTask<T> {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl<T: Send + 'static> WizardTask<T> {
    pub fn start(
        timeout: Duration,
        run: impl FnOnce(&StreamControl) -> Result<T, SetupError> + Send + 'static,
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

    pub fn poll(&self) -> Option<Result<T, SetupError>> {
        let receiver = self
            .0
            .receiver
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        match receiver.try_recv() {
            Ok(result) => Some(result),
            Err(mpsc::TryRecvError::Disconnected) => Some(Err(SetupError::TestFailed)),
            Err(mpsc::TryRecvError::Empty) if Instant::now() >= self.0.deadline => {
                self.0.control.cancel();
                Some(Err(SetupError::TimedOut))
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
            Arc::new(
                OllamaProvider::new(&setup.connection.base_url)
                    .with_timeout(model_verification::METADATA_TIMEOUT)
                    .with_generation_timeout(wait)
                    .with_proxy(self.settings.proxy.clone()),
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
