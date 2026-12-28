//! Bounded background worker for the shared deterministic waiting service (Milestone 2E.4).
//!
//! The waiting service is one authoritative instance over the durable task store. Running
//! `TaskWaitService::tick()` directly on the egui/eframe render thread blocks the window while
//! filesystem, process or SQLite observations complete — with a large due batch or a slow/suspended
//! volume that is a visible UI freeze. This module owns exactly one worker thread per application
//! process: the GUI requests at most one bounded tick at a time and receives the report later
//! through a channel, so repainting, resizing and ordinary file management stay responsive.
//!
//! It is not a daemon, not a scheduler and not a second waiting engine: the worker only calls the
//! same `TaskWaitService::tick()` and keeps no per-wait thread, transaction or model resource.

use rc_runtime::durable_tasks::TaskError;
use rc_runtime::task_wait_service::{TaskWaitService, WaitTickReport};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::JoinHandle;
use std::time::Duration;

enum WorkerCommand {
    Tick(TaskWaitService),
    Shutdown,
}

/// One shared, bounded background waiter thread.
pub struct TaskWaitWorker {
    commands: Sender<WorkerCommand>,
    reports: Receiver<Result<WaitTickReport, TaskError>>,
    in_flight: Arc<AtomicBool>,
    shutdown: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl TaskWaitWorker {
    /// Spawn the single worker bound to the profile's waiting service.
    pub fn spawn(service: TaskWaitService) -> Self {
        let (command_sender, command_receiver) = mpsc::channel::<WorkerCommand>();
        let (report_sender, report_receiver) = mpsc::channel::<Result<WaitTickReport, TaskError>>();
        let in_flight = Arc::new(AtomicBool::new(false));
        let shutdown = Arc::new(AtomicBool::new(false));
        let worker_shutdown = Arc::clone(&shutdown);
        let worker_in_flight = Arc::clone(&in_flight);
        let handle = std::thread::Builder::new()
            .name("rc-task-wait".into())
            .spawn(move || {
                let mut owned_service = Some(service);
                while let Ok(command) = command_receiver.recv() {
                    match command {
                        WorkerCommand::Shutdown => {
                            worker_shutdown.store(true, Ordering::SeqCst);
                            break;
                        }
                        WorkerCommand::Tick(service) => {
                            let result =
                                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                    service.tick()
                                }))
                                .unwrap_or_else(|_| {
                                    Err(TaskError::InvalidInput(
                                        "waiting worker panicked during a bounded tick".into(),
                                    ))
                                });
                            worker_in_flight.store(false, Ordering::SeqCst);
                            if report_sender.send(result).is_err() {
                                break;
                            }
                            if worker_shutdown.load(Ordering::SeqCst) {
                                break;
                            }
                        }
                    }
                }
                drop(owned_service.take());
            })
            .expect("spawn the bounded waiting worker");
        Self {
            commands: command_sender,
            reports: report_receiver,
            in_flight,
            shutdown,
            handle: Some(handle),
        }
    }

    /// Ask the worker to perform one bounded tick. Returns false when a tick is already in flight
    /// or the worker has stopped, so the caller never queues an unbounded backlog.
    pub fn request_tick(&self, service: &TaskWaitService) -> bool {
        if self.in_flight.swap(true, Ordering::SeqCst) {
            return false;
        }
        if self
            .commands
            .send(WorkerCommand::Tick(service.clone()))
            .is_err()
        {
            self.in_flight.store(false, Ordering::SeqCst);
            return false;
        }
        true
    }

    /// Non-blocking: take the next completed report if one is ready.
    pub fn try_recv(&self) -> Option<Result<WaitTickReport, TaskError>> {
        match self.reports.try_recv() {
            Ok(report) => {
                self.in_flight.store(false, Ordering::SeqCst);
                Some(report)
            }
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => {
                self.in_flight.store(false, Ordering::SeqCst);
                None
            }
        }
    }

    pub fn is_in_flight(&self) -> bool {
        self.in_flight.load(Ordering::SeqCst)
    }

    pub fn is_finished(&self) -> bool {
        self.handle.as_ref().is_none_or(JoinHandle::is_finished)
    }
}

impl Drop for TaskWaitWorker {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::SeqCst);
        let _ = self.commands.send(WorkerCommand::Shutdown);
        if let Some(handle) = self.handle.take() {
            // Wait briefly for an idle worker; a slow external observation cannot hang window
            // shutdown. The detached thread sees the shutdown flag, exits after at most the
            // current bounded tick and releases its service/database clone.
            let deadline = std::time::Instant::now() + Duration::from_millis(500);
            while !handle.is_finished() && std::time::Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(2));
            }
            if handle.is_finished() {
                let _ = handle.join();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Model;
    use rc_core::config::Settings;
    use rc_core::location::Location;
    use rc_core::process_identity::ProcessStatus;
    use rc_runtime::durable_tasks::{
        AttemptRecord, DurableTaskRecord, TaskState, TaskStore, WaitKind,
    };
    use rc_runtime::session_store::SESSION_DATABASE_FILE;
    use rc_runtime::task_wait_service::{ProcessProbe, WaitServiceConfig};
    use std::sync::Mutex;
    use std::time::Instant;

    fn profile_model(profile: &std::path::Path) -> Model {
        let workspace = profile.join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        let locale_dir =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../rc-i18n/locales");
        let strings = crate::i18n::TranslatorStrings::discover(&locale_dir, "bg");
        Model::boot_in_profile(
            profile,
            Settings {
                language: "bg".into(),
                ..Settings::default()
            },
            Box::new(strings),
            Location::local(&workspace),
            Location::local(&workspace),
        )
    }

    /// A probe that simulates a slow process observation (blocked/filtered process query).
    struct SlowProbe {
        delay: Duration,
        calls: Mutex<usize>,
    }

    impl ProcessProbe for SlowProbe {
        fn observe(&self, _pid: u32, _started: Option<&str>) -> ProcessStatus {
            *self.calls.lock().unwrap() += 1;
            std::thread::sleep(self.delay);
            ProcessStatus::Running
        }
    }

    fn seed_due_process_waits(store: &rc_runtime::durable_tasks::SqliteTaskStore, count: u32) {
        let now = 1_000;
        let mut task = DurableTaskRecord::new(
            "task:slow-waits",
            "Wait responsiveness fixture",
            "Measure GUI blocking while observing due waits.",
            "feature",
            "engineering",
            now,
        )
        .unwrap();
        task.responsible_agent_id = Some("agent-a".into());
        task.seal();
        let revision = task
            .new_revision("Wait responsiveness fixture", &task.objective, now, None)
            .unwrap();
        store.create_task(&task, &revision).unwrap();
        let task = store
            .transition_task(
                &task.id,
                task.record_revision,
                TaskState::Ready,
                now + 1,
                None,
            )
            .unwrap();
        let mut attempt =
            AttemptRecord::start("attempt:slow:1", &task.id, 1, "agent-a", now + 2).unwrap();
        attempt.seal();
        store.start_attempt(&attempt).unwrap();
        for index in 0..count {
            let mut wait = rc_runtime::durable_tasks::WaitingConditionRecord::new(
                &format!("wait:slow:{index:02}"),
                &task.id,
                Some(&attempt.id),
                WaitKind::Compilation,
                &format!("slow compilation {index}"),
                now + 10,
            )
            .unwrap();
            wait.task_revision = 1;
            wait.attempt_agent_id = Some("agent-a".into());
            wait.automatic_observation = true;
            wait.event_source = rc_runtime::durable_tasks::WaitEventSource::Process {
                pid: 40_000 + index,
                started: Some("start-token".into()),
                label: format!("slow-compile-{index}"),
            };
            wait.next_check_at = Some(now + 10);
            wait.next_due_at = Some(now + 10);
            wait.seal();
            store
                .register_task_wait(&wait, None, None, None, now + 10)
                .unwrap();
        }
    }

    fn test_service(
        store: &rc_runtime::durable_tasks::SqliteTaskStore,
        delay: Duration,
    ) -> (TaskWaitService, Arc<SlowProbe>) {
        let probe = Arc::new(SlowProbe {
            delay,
            calls: Mutex::new(0),
        });
        let service = TaskWaitService::new(store.clone(), Arc::new(|| 5_000))
            .with_process_probe(probe.clone())
            .with_config(WaitServiceConfig {
                batch_limit: 32,
                ..WaitServiceConfig::default()
            });
        (service, probe)
    }

    #[test]
    fn background_worker_keeps_the_gui_poll_non_blocking_during_slow_observations() {
        let profile = tempfile::tempdir().unwrap();
        let model = profile_model(profile.path());
        let store = model.durable_task_store().unwrap().clone();
        seed_due_process_waits(&store, 12);
        let (service, probe) = test_service(&store, Duration::from_millis(20));

        // Synchronous tick on the render thread blocks for the whole observation batch.
        let started = Instant::now();
        let report = service.tick().unwrap();
        let synchronous = started.elapsed();
        assert_eq!(report.examined, 12);
        assert!(
            synchronous >= Duration::from_millis(200),
            "slow probe fixture should visibly block the caller: {synchronous:?}"
        );
        // Reschedule the same waits into the past so the async path observes them again.
        for index in 0..12 {
            store
                .schedule_wait_due(&format!("wait:slow:{index:02}"), Some(1), 5_000)
                .unwrap();
        }
        let (service, async_probe) = test_service(&store, Duration::from_millis(20));
        let worker = TaskWaitWorker::spawn(service.clone());
        let mut model = model;
        model.task_wait_service = Some(service.clone());
        model.task_wait_worker = Some(worker);
        model.task_wait_last_poll_at = None;
        model.task_wait_next_due_at = Some(1);

        let started = Instant::now();
        let changed = model.poll_task_waits(1);
        let poll_elapsed = started.elapsed();
        assert!(!changed, "the tick is still running on the worker");
        assert!(
            poll_elapsed < Duration::from_millis(100),
            "poll must return immediately while the worker observes: {poll_elapsed:?}"
        );
        assert!(model.task_wait_tick_in_flight());
        // Wait for the worker result without blocking the GUI loop.
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut applied = false;
        while Instant::now() < deadline {
            let _ = model.poll_task_waits(1);
            if !model.task_wait_tick_in_flight() {
                applied = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(applied, "worker report should reach the model");
        assert!(!model.task_wait_tick_in_flight());
        assert_eq!(*async_probe.calls.lock().unwrap(), 12);
        assert_eq!(*probe.calls.lock().unwrap(), 12);
        // Clean shutdown: dropping the model stops and joins the idle worker promptly.
        let started = Instant::now();
        drop(model);
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "idle worker must shut down cleanly"
        );
    }

    #[test]
    fn worker_never_queues_a_second_tick_while_one_is_in_flight_and_shuts_down() {
        let profile = tempfile::tempdir().unwrap();
        let model = profile_model(profile.path());
        let store = model.durable_task_store().unwrap().clone();
        seed_due_process_waits(&store, 4);
        let (service, probe) = test_service(&store, Duration::from_millis(60));
        let worker = TaskWaitWorker::spawn(service.clone());
        assert!(worker.request_tick(&service));
        assert!(
            !worker.request_tick(&service),
            "bounded: one tick at a time"
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut report = None;
        while Instant::now() < deadline && report.is_none() {
            report = worker.try_recv();
            std::thread::sleep(Duration::from_millis(5));
        }
        let report = report.expect("worker returned a report").unwrap();
        assert_eq!(report.examined, 4);
        assert_eq!(*probe.calls.lock().unwrap(), 4);
        let started = Instant::now();
        drop(worker);
        assert!(started.elapsed() < Duration::from_secs(1));
        // Sanity: the profile database lives at the expected profile-local path.
        assert!(profile.path().join(SESSION_DATABASE_FILE).is_file());
    }
}
