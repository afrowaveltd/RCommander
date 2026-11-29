use super::{Progress, Run, VerificationError};
use rc_llm::StreamControl;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

/// A frontend shares one gate across its picker and setup dialogs.
#[derive(Default)]
pub struct VerificationGate(Arc<Mutex<Option<StreamControl>>>);

struct Attempt(Arc<Mutex<Option<StreamControl>>>);

impl Drop for Attempt {
    fn drop(&mut self) {
        self.0
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take();
    }
}

impl VerificationGate {
    pub fn is_busy(&self) -> bool {
        self.0
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .is_some()
    }

    pub fn cancel(&self) {
        if let Some(control) = self
            .0
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .as_ref()
        {
            control.cancel();
        }
    }

    pub fn start<T: Send + 'static, E: From<VerificationError> + Send + 'static>(
        &self,
        response_wait: Duration,
        work: impl FnOnce(&mut Run<'_>) -> Result<T, E> + Send + 'static,
    ) -> Result<VerificationTask<T, E>, VerificationError> {
        let control = StreamControl::default();
        {
            let mut slot = self.0.lock().unwrap_or_else(|error| error.into_inner());
            if slot.is_some() {
                return Err(VerificationError::Busy);
            }
            *slot = Some(control.clone());
        }
        let attempt = Attempt(self.0.clone());
        let phase = Arc::new(Mutex::new(Progress::Inspecting));
        let (sender, receiver) = mpsc::channel();
        let worker_control = control.clone();
        let worker_phase = phase.clone();
        std::thread::Builder::new()
            .name("model-verification".into())
            .spawn(move || {
                let result = work(&mut Run {
                    control: &worker_control,
                    response_wait,
                    progress: &mut |phase| {
                        *worker_phase
                            .lock()
                            .unwrap_or_else(|error| error.into_inner()) = phase;
                    },
                });
                drop(attempt);
                let _ = sender.send(result);
            })
            .map_err(|_| VerificationError::Interrupted)?;
        Ok(VerificationTask(Arc::new(State {
            control,
            phase,
            receiver: Mutex::new(receiver),
            started: Instant::now(),
            cancelled_by_user: AtomicBool::new(false),
        })))
    }
}

#[derive(Clone, Debug)]
pub struct VerificationTask<T, E>(Arc<State<T, E>>);

#[derive(Debug)]
struct State<T, E> {
    control: StreamControl,
    phase: Arc<Mutex<Progress>>,
    receiver: Mutex<mpsc::Receiver<Result<T, E>>>,
    started: Instant,
    cancelled_by_user: AtomicBool,
}

impl<T, E> Drop for State<T, E> {
    fn drop(&mut self) {
        self.control.cancel();
    }
}

impl<T, E> PartialEq for VerificationTask<T, E> {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl<T, E: From<VerificationError>> VerificationTask<T, E> {
    pub fn cancel(&self) {
        self.0.cancelled_by_user.store(true, Ordering::Release);
        self.0.control.cancel();
    }

    pub fn progress(&self) -> (Progress, Duration) {
        (
            *self
                .0
                .phase
                .lock()
                .unwrap_or_else(|error| error.into_inner()),
            self.0.started.elapsed(),
        )
    }

    pub fn poll(&self) -> Option<Result<T, E>> {
        match self
            .0
            .receiver
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .try_recv()
        {
            Ok(_) if self.0.cancelled_by_user.load(Ordering::Acquire) => {
                Some(Err(VerificationError::Cancelled.into()))
            }
            Ok(result) => Some(result),
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => {
                Some(Err(VerificationError::Interrupted.into()))
            }
        }
    }
}
