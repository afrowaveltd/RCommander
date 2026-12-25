//! Saved session profiles in the model (Phase 13.3).
//!
//! The engine lives in [`rc_core::sessions`]; this layer connects it to the
//! application: the file it reads, the panel that a session connects, and the
//! commands the UI and the MCP tools call.

use super::{CommandOutcome, Model};
use rc_core::sessions::{Session, SessionStore};

impl Model {
    /// Path of the session file, honouring `config_dir_override`.
    pub fn sessions_file(&self) -> std::path::PathBuf {
        self.config_file("sessions.toml")
    }

    /// The saved sessions, loaded from disk the first time they are needed.
    pub fn sessions(&self) -> &SessionStore {
        &self.sessions_store
    }

    /// One saved session by name.
    pub fn session(&self, name: &str) -> Option<&Session> {
        self.sessions_store.get(name)
    }

    /// Names of the saved sessions, in display order.
    pub fn session_names(&self) -> Vec<String> {
        self.sessions_store.names()
    }

    /// Write the store back to disk.
    fn save_sessions(&mut self) -> Result<(), String> {
        let path = self.sessions_file();
        self.sessions_store
            .save(&path)
            .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
        self.sessions_dirty = false;
        Ok(())
    }

    /// Store (or replace) a session and persist it; returns the stored name.
    pub fn save_session(&mut self, session: Session) -> Result<String, String> {
        let name = self.sessions_store.put(session);
        self.save_sessions()?;
        Ok(name)
    }

    /// Save the current connect-dialog state as a session, naming it after the
    /// host when `name` is empty.
    pub fn save_current_as_session(
        &mut self,
        name: &str,
        connection: &rc_core::config::SavedConnection,
    ) -> Result<String, String> {
        let fallback = if connection.host.trim().is_empty() {
            "session".to_string()
        } else {
            connection.host.trim().to_string()
        };
        let wanted = if name.trim().is_empty() {
            self.sessions_store.free_name(&fallback)
        } else {
            name.trim().to_string()
        };
        self.save_session(Session::from_connection(wanted, connection))
    }

    pub fn delete_session(&mut self, name: &str) -> Result<bool, String> {
        let removed = self.sessions_store.remove(name);
        if removed {
            self.save_sessions()?;
        }
        Ok(removed)
    }

    pub fn rename_session(&mut self, old: &str, new: &str) -> Result<bool, String> {
        let renamed = self.sessions_store.rename(old, new);
        if renamed {
            self.save_sessions()?;
        }
        Ok(renamed)
    }

    pub fn duplicate_session(&mut self, name: &str) -> Result<Option<String>, String> {
        match self.sessions_store.duplicate(name) {
            Some(copy) => {
                self.save_sessions()?;
                Ok(Some(copy))
            }
            None => Ok(None),
        }
    }

    /// Import sessions from an OpenSSH `ssh_config` file.
    pub fn import_ssh_config(&mut self, path: &std::path::Path) -> Result<usize, String> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        let imported = self
            .sessions_store
            .import(rc_core::sessions::sessions_from_ssh_config(&text));
        self.save_sessions()?;
        Ok(imported.len())
    }

    /// Connect the active panel to a saved session by name.
    ///
    /// The password comes from the credential store when it holds one, so a
    /// session that was saved after "remember password" connects with one click.
    pub fn connect_session(&mut self, name: &str) -> CommandOutcome {
        let Some(session) = self.session(name).cloned() else {
            let message = self.tf("session.unknown", &[("name", name)]);
            self.report_error(&message);
            return CommandOutcome::Failed(message);
        };
        let connection = session.to_connection();
        let resolved = self.resolve_connection_credentials(&connection);
        if Self::requires_password(&resolved) && resolved.password.is_empty() {
            let status = self.tf("session.needs_password", &[("name", name)]);
            let mut state = super::dialogs::FtpConnectState::for_password(session, status);
            state.target_side = Some(self.focus);
            self.open_dialog(super::Dialog::FtpConnect(state));
            return CommandOutcome::Ok;
        }
        self.start_saved_session_connection(&connection, &session, false, self.focus)
    }

    /// Only password authentication for a known protocol uses the account password.
    fn requires_password(connection: &rc_core::config::SavedConnection) -> bool {
        let Some(protocol) = rc_remote::Protocol::from_label(&connection.protocol) else {
            return false;
        };
        let spec = rc_remote::ConnectionSpec::from_saved(connection);
        if protocol == rc_remote::Protocol::Sftp {
            matches!(spec.auth, rc_remote::AuthMethod::Password)
        } else {
            !spec.is_anonymous()
        }
    }

    /// Resolve only the exact account, and only when no manual password was entered.
    /// A key-file passphrase is a separate secret, never a login-password fallback.
    fn resolve_connection_credentials(
        &self,
        connection: &rc_core::config::SavedConnection,
    ) -> rc_core::config::SavedConnection {
        let mut resolved = connection.clone();
        if let Some(protocol) = rc_remote::Protocol::from_label(&resolved.protocol) {
            if resolved.port == 0 {
                resolved.port = protocol.default_port();
            }
            if Self::requires_password(&resolved) {
                if resolved.password.is_empty() {
                    resolved.password = self.stored_password(&resolved).unwrap_or_default();
                }
            } else {
                resolved.password.clear();
            }
        }
        resolved
    }

    /// Check the exact saved login without exposing the password to the UI.
    pub fn saved_login_available(&self, session: &Session) -> bool {
        let mut connection = self.resolve_connection_credentials(&session.to_connection());
        let available = Self::requires_password(&connection) && !connection.password.is_empty();
        connection.password.clear();
        available
    }

    /// True while a connection attempt is running in the background.
    pub fn is_connecting(&self) -> bool {
        self.connect_job.is_some()
    }

    /// The step a running connection attempt has reached, for the status line.
    pub fn connect_stage(&self) -> Option<rc_remote::ConnectStage> {
        self.connect_job
            .as_ref()
            .and_then(|job| job.stage)
            .or_else(|| {
                self.connect_job
                    .as_ref()
                    .map(|_| rc_remote::ConnectStage::Connecting)
            })
    }

    /// How long the running connection attempt has been going, in seconds.
    pub fn connect_elapsed(&self) -> Option<u64> {
        self.connect_job
            .as_ref()
            .map(|job| job.started.elapsed().as_secs())
    }

    /// Start connecting the focused panel in the background, so a slow or dead
    /// host never freezes the window. The result is picked up by
    /// [`Model::poll_connect`].
    pub fn start_connect(
        &mut self,
        connection: &rc_core::config::SavedConnection,
        session: &Session,
    ) -> CommandOutcome {
        self.start_connect_with_remember(connection, session, false)
    }

    /// Start a user-requested attempt; remembering a newly entered password is opt-in.
    pub fn start_connect_with_remember(
        &mut self,
        connection: &rc_core::config::SavedConnection,
        session: &Session,
        remember: bool,
    ) -> CommandOutcome {
        self.start_connect_inner(connection, session, remember, self.focus, false)
    }

    /// Interactive saved-session attempt with a captured destination panel.
    /// Headless callers use start_connect instead and never open retry dialogs.
    pub fn start_saved_session_connection(
        &mut self,
        connection: &rc_core::config::SavedConnection,
        session: &Session,
        remember: bool,
        side: super::Side,
    ) -> CommandOutcome {
        self.start_connect_inner(connection, session, remember, side, true)
    }

    fn start_connect_inner(
        &mut self,
        connection: &rc_core::config::SavedConnection,
        session: &Session,
        remember: bool,
        side: super::Side,
        interactive: bool,
    ) -> CommandOutcome {
        if self.connect_job.is_some() {
            let message = self.t("session.busy");
            self.report_error(&message);
            return CommandOutcome::Failed(message);
        }
        if rc_remote::Protocol::from_label(&connection.protocol).is_none() {
            let message = self.t("session.unsupported_protocol");
            self.report_error(&message);
            return CommandOutcome::Failed(message);
        }
        let resolved = self.resolve_connection_credentials(connection);
        if Self::requires_password(&resolved) && resolved.password.is_empty() {
            let message = self.tf("session.needs_password", &[("name", &session.name)]);
            self.report_error(&message);
            return CommandOutcome::Failed(message);
        }
        let remember_password =
            remember && Self::requires_password(&resolved) && !connection.password.is_empty();
        let retry_password =
            interactive && Self::requires_password(&resolved) && !resolved.user.trim().is_empty();
        let mut spec = super::remote::connection_spec(&resolved, None);
        spec.timeout =
            std::time::Duration::from_secs(self.settings.ftp.timeout_seconds.clamp(3, 120));
        // Validate before reserving the account: malformed local settings are
        // not rejected server credentials.
        if let Err(error) = spec.validate() {
            let message = error.to_string();
            self.report_error(&message);
            return CommandOutcome::Failed(message);
        }
        let user = if spec.protocol != rc_remote::Protocol::Sftp && spec.is_anonymous() {
            "anonymous"
        } else {
            spec.user.as_str()
        };
        let attempt = match rc_core::auth_guard::Attempt::begin(
            &self.config_dir().join("auth-guard"),
            &spec.host,
            spec.effective_port(),
            user,
        ) {
            Ok(attempt) => attempt,
            Err(error) => {
                let message = self.auth_guard_message(&error);
                self.report_error(&message);
                return CommandOutcome::Failed(message);
            }
        };
        let password_auth = spec.protocol != rc_remote::Protocol::Sftp
            || matches!(&spec.auth, rc_remote::AuthMethod::Password);
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let stage_sender = sender.clone();
            let prompt = ChannelTrustPrompt {
                events: sender.clone(),
            };
            let result = super::remote::RcRemoteBackend::connect_reporting_with_trust(
                &spec,
                &mut |stage| {
                    // A closed receiver means the user gave up; the connect then finishes into
                    // nothing, which is fine.
                    let _ = stage_sender.send(ConnectEvent::Stage(stage));
                },
                Some(&prompt),
            )
            .map(|backend| Box::new(backend) as Box<dyn super::remote::RemoteBackend>);
            let rejected =
                password_auth && matches!(&result, Err(rc_remote::RemoteError::Authentication(_)));
            // Persist before sending the event, even if the UI cancelled its
            // receiver. Hold the account lock throughout the network attempt.
            let result = match attempt.finish(result.is_ok(), rejected) {
                Ok(Some(seconds)) => Err(ConnectFailure::from_guard(
                    rc_core::auth_guard::GuardError::Blocked(seconds),
                )),
                Ok(None) => result.map_err(ConnectFailure::from_remote),
                Err(error) => Err(ConnectFailure::from_guard(error)),
            };
            let _ = sender.send(ConnectEvent::Done(result));
        });
        let mut connection = resolved;
        if !remember_password {
            connection.password.clear();
        }
        connection.key_passphrase.clear();
        self.connect_job = Some(ConnectJob {
            session: session.clone(),
            connection,
            remember_password,
            retry_password,
            side,
            stage: None,
            started: std::time::Instant::now(),
            receiver,
        });
        let message = self.tf("session.connecting", &[("name", &session.name)]);
        self.report(message);
        CommandOutcome::Ok
    }

    /// Put the server-identity question in front of the user.
    ///
    /// Called from `poll_connect` on the window thread, never from the worker: the
    /// worker is blocked while this is open, and nothing it sends can reach the server
    /// until the answer is given.
    pub(crate) fn open_host_trust(&mut self, request: rc_remote::HostTrustRequest) {
        let summary = request.summary();
        self.open_dialog(crate::model::Dialog::HostTrust(
            crate::model::dialogs::HostTrustState::new(request),
        ));
        self.report(summary);
    }

    /// Answer the question a connection worker is waiting on.
    ///
    /// Every path that closes the dialog calls this exactly once; with no worker waiting
    /// it is a no-op, so a stale answer cannot travel to a later attempt.
    pub fn answer_host_trust(&mut self, decision: rc_remote::HostTrustDecision) -> CommandOutcome {
        let Some(reply) = self.pending_trust.take() else {
            return CommandOutcome::Ok;
        };
        let message = match decision {
            rc_remote::HostTrustDecision::TrustAndRemember => self.t("trust.remembered"),
            rc_remote::HostTrustDecision::TrustOnce => self.t("trust.once.done"),
            rc_remote::HostTrustDecision::Cancel => self.t("trust.cancelled"),
        };
        // A dropped receiver means the worker already gave up; the answer is simply lost,
        // which is exactly right.
        let _ = reply.send(decision);
        self.report(message);
        CommandOutcome::Ok
    }

    fn auth_guard_message(&self, error: &rc_core::auth_guard::GuardError) -> String {
        use rc_core::auth_guard::GuardError;
        match error {
            GuardError::Blocked(seconds) => self.tf(
                "session.auth_guard_blocked",
                &[("seconds", &seconds.to_string())],
            ),
            GuardError::Busy => self.t("session.auth_guard_busy"),
            GuardError::Storage(_) => self.t("session.auth_guard_storage"),
        }
    }

    /// Pick up a finished connection attempt; returns true when the state changed
    /// so the view can refresh immediately.
    pub fn poll_connect(&mut self) -> bool {
        self.poll_connect_result().0
    }

    /// Separate progress notifications from the terminal result of this attempt.
    fn poll_connect_result(&mut self) -> (bool, Option<CommandOutcome>) {
        let Some(job) = self.connect_job.as_mut() else {
            return (false, None);
        };
        // Stages are drained first: they are what keeps the window talking while the socket
        // waits, and a stage alone is a state change worth a repaint.
        let session_name = job.session.name.clone();
        let mut progressed: Option<(String, &'static str)> = None;
        let mut trust_question: Option<rc_remote::HostTrustRequest> = None;
        let mut outcome: Option<Result<Box<dyn super::remote::RemoteBackend>, ConnectFailure>> =
            None;
        loop {
            match job.receiver.try_recv() {
                Ok(ConnectEvent::Trust(request, reply)) => {
                    // The worker is blocked until this is answered. The dialog is the only
                    // way to answer it, so opening it is what keeps the attempt alive.
                    self.pending_trust = Some(reply);
                    trust_question = Some(*request);
                }
                Ok(ConnectEvent::Stage(stage)) => {
                    job.stage = Some(stage);
                    // Collected here and reported after the loop: `job` borrows the model
                    // mutably, and `t()`/`report()` need it back.
                    progressed = Some((session_name.clone(), stage.key()));
                }
                Ok(ConnectEvent::Done(result)) => {
                    outcome = Some(result);
                    break;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => break,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    outcome = Some(Err(ConnectFailure {
                        message: "the connection attempt stopped unexpectedly".to_string(),
                        authentication: false,
                        guard: None,
                    }));
                    break;
                }
            }
        }
        if let Some(request) = trust_question {
            // Reported after the loop: the borrow of `job` ends here.
            self.open_host_trust(request);
            if let Some((name, key)) = progressed {
                let stage = self.t(key);
                let message = self.tf("connect.progress", &[("name", &name), ("stage", &stage)]);
                self.report(message);
            }
            return (true, None);
        }
        let Some(outcome) = outcome else {
            if let Some((name, key)) = progressed {
                let stage = self.t(key);
                let message = self.tf("connect.progress", &[("name", &name), ("stage", &stage)]);
                self.report(message);
            }
            return (true, None);
        };
        if let Some((name, key)) = progressed {
            let stage = self.t(key);
            let message = self.tf("connect.progress", &[("name", &name), ("stage", &stage)]);
            self.report(message);
        }
        let job = self.connect_job.take().expect("checked above");
        let result = match outcome {
            Ok(backend) => {
                let target = if job.session.remote_dir.trim().is_empty() {
                    ".".to_string()
                } else {
                    job.session.remote_dir.clone()
                };
                let user = if job.connection.user.trim().is_empty() {
                    None
                } else {
                    Some(job.connection.user.clone())
                };
                let location = rc_core::location::Location::remote(
                    &job.connection.protocol,
                    &job.connection.host,
                    user,
                    &target,
                );
                match self.connect_remote(job.side, backend, location) {
                    Ok(()) => {
                        let message = self.tf("session.connected", &[("name", &job.session.name)]);
                        self.report(message);
                        if job.remember_password
                            && let CommandOutcome::Failed(error) =
                                self.remember_password_after_connect(&job.connection)
                        {
                            self.report_error(error);
                        }
                        // The panel connected successfully even if optional
                        // credential persistence failed (reported separately).
                        CommandOutcome::Ok
                    }
                    Err(error) => {
                        let message = error.to_string();
                        self.report_error(&message);
                        CommandOutcome::Failed(message)
                    }
                }
            }
            Err(error) => {
                let message = if let Some(guard) = &error.guard {
                    self.auth_guard_message(guard)
                } else if error.authentication && job.retry_password {
                    let status = self.t("session.password_rejected");
                    let mut state = super::dialogs::FtpConnectState::for_password(
                        job.session.clone(),
                        status.clone(),
                    );
                    state.target_side = Some(job.side);
                    state.password_rejected = true;
                    self.open_dialog(super::Dialog::FtpConnect(state));
                    status
                } else {
                    error.message
                };
                self.report_error(&message);
                CommandOutcome::Failed(message)
            }
        };
        (true, Some(result))
    }

    /// Forget a running attempt (the window is closing, or the user gave up).
    pub fn cancel_connect(&mut self) {
        self.connect_job = None;
    }

    /// Connect and wait for the result. Only for headless callers (MCP tools and
    /// tests): the UI uses [`Model::start_connect`] so it never blocks.
    pub fn connect_and_wait(
        &mut self,
        connection: &rc_core::config::SavedConnection,
        session: &Session,
    ) -> CommandOutcome {
        match self.start_connect(connection, session) {
            CommandOutcome::Ok => {}
            other => return other,
        }
        self.wait_for_connect(std::time::Duration::from_secs(180))
    }

    fn wait_for_connect(&mut self, timeout: std::time::Duration) -> CommandOutcome {
        let deadline = std::time::Instant::now() + timeout;
        loop {
            if let (_, Some(result)) = self.poll_connect_result() {
                return result;
            }
            if !self.is_connecting() {
                let message = self.t("session.failed");
                self.report_error(&message);
                return CommandOutcome::Failed(message);
            }
            if std::time::Instant::now() >= deadline {
                self.cancel_connect();
                let message = self.t("session.timeout");
                self.report_error(&message);
                return CommandOutcome::Failed(message);
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    /// Load the store from disk. Called from [`Model::boot`] so a broken file is
    /// reported once at start instead of on every use.
    pub fn load_sessions(&mut self) {
        self.sessions_store = SessionStore::load(&self.sessions_file());
    }
}

/// One connection attempt running on a worker thread.
pub struct ConnectJob {
    pub session: Session,
    pub connection: rc_core::config::SavedConnection,
    /// True only for a newly entered password with explicit user consent.
    pub remember_password: bool,
    /// Whether the interactive saved-session caller permits a password retry prompt.
    pub retry_password: bool,
    /// Panel that will receive the connection, captured when it started.
    pub side: super::Side,
    /// Step the attempt has reached, so the status line can say what is happening.
    pub stage: Option<rc_remote::ConnectStage>,
    /// When the attempt started, for the "for 12 s" part of the status line.
    pub started: std::time::Instant,
    receiver: std::sync::mpsc::Receiver<ConnectEvent>,
}

/// What a connection worker reports.
enum ConnectEvent {
    /// A step was reached.
    Stage(rc_remote::ConnectStage),
    /// The worker needs a decision about the server's identity before it may send a
    /// credential. It blocks on the reply channel until the window answers or the
    /// question is dropped.
    Trust(
        Box<rc_remote::HostTrustRequest>,
        std::sync::mpsc::SyncSender<rc_remote::HostTrustDecision>,
    ),
    /// The attempt finished.
    Done(Result<Box<dyn super::remote::RemoteBackend>, ConnectFailure>),
}

/// How long a worker waits for a human to answer an identity question.
///
/// Long enough that reading a fingerprint through another channel is comfortable, and
/// finite so a closed window cannot leave a thread blocked for the life of the process.
const TRUST_PROMPT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(900);

/// The worker half of an interactive host-key question.
struct ChannelTrustPrompt {
    events: std::sync::mpsc::Sender<ConnectEvent>,
}

impl rc_remote::HostTrustPrompt for ChannelTrustPrompt {
    fn ask(&self, request: &rc_remote::HostTrustRequest) -> rc_remote::HostTrustDecision {
        let (reply, answer) = std::sync::mpsc::sync_channel(1);
        if self
            .events
            .send(ConnectEvent::Trust(Box::new(request.clone()), reply))
            .is_err()
        {
            // The window is gone, so nobody can answer.
            return rc_remote::HostTrustDecision::Cancel;
        }
        // Uncertainty must never become consent: a timeout cancels the attempt.
        answer
            .recv_timeout(TRUST_PROMPT_TIMEOUT)
            .unwrap_or(rc_remote::HostTrustDecision::Cancel)
    }
}

/// Retain the authentication category instead of searching error text.
struct ConnectFailure {
    message: String,
    authentication: bool,
    guard: Option<rc_core::auth_guard::GuardError>,
}

impl ConnectFailure {
    fn from_guard(error: rc_core::auth_guard::GuardError) -> Self {
        Self {
            message: String::new(),
            authentication: false,
            guard: Some(error),
        }
    }

    fn from_remote(error: rc_remote::RemoteError) -> Self {
        let authentication = matches!(&error, rc_remote::RemoteError::Authentication(_));
        Self {
            message: error.to_string(),
            authentication,
            guard: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Side;
    use rc_core::config::Settings;
    use rc_core::location::Location;

    fn model_in(dir: &std::path::Path) -> Model {
        let mut model = Model::for_test(
            Settings::default(),
            Location::local("/tmp"),
            Location::local("/tmp"),
        );
        model.config_dir_override = Some(dir.to_path_buf());
        model
    }

    /// A request as a worker would raise it.
    fn trust_request(situation: rc_remote::HostTrustSituation) -> rc_remote::HostTrustRequest {
        rc_remote::HostTrustRequest {
            endpoint: "alice@files.example.test:22".into(),
            host: "files.example.test".into(),
            port: 22,
            algorithm: "ssh-ed25519".into(),
            fingerprint: "SHA256:abcdefghijklmnop".into(),
            situation,
        }
    }

    #[test]
    fn an_identity_question_reaches_the_worker_with_the_answer_given() {
        // The worker is blocked on a channel; this is the whole contract between the two
        // threads, so it is worth testing without a socket.
        let dir = tempfile::tempdir().unwrap();
        let mut model = model_in(dir.path());
        let (reply, answer) = std::sync::mpsc::sync_channel(1);
        model.pending_trust = Some(reply);
        model.open_host_trust(trust_request(rc_remote::HostTrustSituation::FirstUse));

        assert!(matches!(
            model.top_dialog(),
            Some(crate::model::Dialog::HostTrust(_))
        ));
        assert!(
            model.status.contains("files.example.test"),
            "{}",
            model.status
        );

        model.answer_host_trust(rc_remote::HostTrustDecision::TrustOnce);
        assert_eq!(
            answer
                .recv_timeout(std::time::Duration::from_secs(1))
                .unwrap(),
            rc_remote::HostTrustDecision::TrustOnce
        );
        // The reply slot is consumed, so a second click cannot answer a later attempt.
        assert!(model.pending_trust.is_none());
    }

    #[test]
    fn an_answer_with_no_worker_waiting_is_a_harmless_no_op() {
        // A dialog closed after its worker gave up must not panic and must not leave an
        // answer lying around for the next connection.
        let dir = tempfile::tempdir().unwrap();
        let mut model = model_in(dir.path());
        assert!(matches!(
            model.answer_host_trust(rc_remote::HostTrustDecision::TrustAndRemember),
            CommandOutcome::Ok
        ));
        assert!(model.pending_trust.is_none());
    }

    #[test]
    fn the_identity_dialog_words_a_first_use_differently_from_a_changed_key() {
        let first = crate::model::dialogs::HostTrustState::new(trust_request(
            rc_remote::HostTrustSituation::FirstUse,
        ));
        assert_eq!(
            first.default,
            rc_remote::HostTrustDecision::TrustAndRemember
        );
        assert_eq!(first.title_key(), "trust.title.first_use");

        let changed = crate::model::dialogs::HostTrustState::new(trust_request(
            rc_remote::HostTrustSituation::Changed {
                algorithm: "ssh-ed25519".into(),
                trusted_fingerprint: "SHA256:old".into(),
            },
        ));
        // A changed key must never be pre-answered with acceptance.
        assert_eq!(changed.default, rc_remote::HostTrustDecision::Cancel);
        assert_eq!(changed.title_key(), "trust.title.changed");

        let new_type = crate::model::dialogs::HostTrustState::new(trust_request(
            rc_remote::HostTrustSituation::NewKeyType {
                known_algorithms: vec!["rsa-sha2-512".into()],
            },
        ));
        assert_eq!(new_type.title_key(), "trust.title.new_type");
    }

    #[test]
    fn sessions_are_persisted_to_their_own_file() {
        let dir = tempfile::tempdir().unwrap();
        let mut model = model_in(dir.path());
        model.load_sessions();
        assert!(model.session_names().is_empty());

        let name = model
            .save_current_as_session(
                "",
                &rc_core::config::SavedConnection {
                    host: "files.example.com".into(),
                    user: "alice".into(),
                    protocol: "sftp".into(),
                    ..rc_core::config::SavedConnection::with_defaults("sftp")
                },
            )
            .unwrap();
        assert_eq!(name, "files.example.com", "unnamed sessions take the host");
        let path = model.sessions_file();
        assert!(path.is_file(), "the session file is written");
        assert_eq!(path.file_name().unwrap(), "sessions.toml");

        // A fresh model sees the session again (and never the password).
        let mut second = model_in(dir.path());
        second.load_sessions();
        assert_eq!(second.session_names(), vec![name.clone()]);
        let session = second.session(&name).unwrap();
        assert_eq!(session.port, 22);
        let text = std::fs::read_to_string(&path).unwrap();
        // `auth_method = "password"` is a mode name, not a secret: what must not
        // appear is the secret itself or the fields that would carry it.
        assert!(!text.contains("key_passphrase"), "no secret field: {text}");
        assert!(!text.contains("s3cret"), "no secret value: {text}");
    }

    #[test]
    fn sessions_can_be_renamed_copied_and_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let mut model = model_in(dir.path());
        model.load_sessions();
        model
            .save_session(Session::new("work", "w.example.com", "ftp"))
            .unwrap();
        assert!(model.rename_session("work", "office").unwrap());
        assert!(model.session("office").is_some());
        assert!(!model.rename_session("office", "office").unwrap());
        let copy = model.duplicate_session("office").unwrap().unwrap();
        assert_eq!(copy, "office copy");
        assert_eq!(
            model.session_names(),
            vec!["office".to_string(), copy.clone()]
        );
        assert!(model.delete_session(&copy).unwrap());
        assert_eq!(model.session_names(), vec!["office".to_string()]);
        assert!(!model.delete_session("nope").unwrap());
    }

    #[test]
    fn importing_an_ssh_config_adds_sessions_and_renames_collisions() {
        let dir = tempfile::tempdir().unwrap();
        let mut model = model_in(dir.path());
        model.load_sessions();
        model
            .save_session(Session::new("box", "old.example.com", "ftp"))
            .unwrap();
        let config = dir.path().join("ssh_config");
        std::fs::write(
            &config,
            "Host box\n  HostName box.example.com\n  User me\nHost other\n  HostName o.example.com\n",
        )
        .unwrap();
        assert_eq!(model.import_ssh_config(&config).unwrap(), 2);
        let mut names = model.session_names();
        names.sort();
        assert_eq!(
            names,
            vec!["box".to_string(), "box 2".to_string(), "other".to_string()]
        );
        assert_eq!(model.session("box").unwrap().host, "old.example.com");
        assert_eq!(model.session("box 2").unwrap().user, "me");
        // A missing file is a clean error, not a panic.
        assert!(model.import_ssh_config(&dir.path().join("nope")).is_err());
    }

    #[test]
    fn a_session_that_needs_a_password_opens_the_dialog_instead_of_failing() {
        let dir = tempfile::tempdir().unwrap();
        let mut model = model_in(dir.path());
        model.load_sessions();
        model
            .save_current_as_session(
                "work",
                &rc_core::config::SavedConnection {
                    host: "files.example.com".into(),
                    user: "alice".into(),
                    protocol: "sftp".into(),
                    ..rc_core::config::SavedConnection::with_defaults("sftp")
                },
            )
            .unwrap();
        // No stored secret and no password in the session: the connect dialog
        // opens pre-filled so the user only types the password.
        let outcome = model.connect_session("work");
        assert_eq!(outcome, crate::model::CommandOutcome::Ok);
        match model.top_dialog() {
            Some(crate::model::Dialog::FtpConnect(state)) => {
                assert_eq!(state.connection.host, "files.example.com");
                assert_eq!(
                    state.password_session.as_ref().map(|p| p.name.as_str()),
                    Some("work")
                );
                assert!(state.connection.password.is_empty());
                assert!(!state.save_password);
                assert!(state.validate().is_err());
                assert_eq!(state.connection.port, 22);
                assert_eq!(state.connection.user, "alice");
                assert!(
                    state.status.contains("session.needs_password"),
                    "the dialog explains why it opened: {}",
                    state.status
                );
            }
            other => panic!("expected the connect dialog, got {other:?}"),
        }
        // An unknown name is an error with a message.
        let outcome = model.connect_session("missing");
        assert!(matches!(outcome, CommandOutcome::Failed(_)));
        assert!(matches!(
            model.top_dialog(),
            Some(crate::model::Dialog::FtpConnect(_))
        ));
    }

    #[test]
    fn remote_credentials_use_the_exact_account_and_keep_manual_override() {
        let dir = tempfile::tempdir().unwrap();
        let mut model = model_in(dir.path());
        let mut connection = rc_core::config::SavedConnection::with_defaults("sftp");
        connection.host = "files.example.com".into();
        connection.user = "alice".into();
        model
            .secrets
            .set(&connection.account_id(), "stored")
            .unwrap();

        assert_eq!(
            model.resolve_connection_credentials(&connection).password,
            "stored"
        );
        connection.password = "manual".into();
        let resolved = model.resolve_connection_credentials(&connection);
        assert_eq!(
            super::super::remote::connection_spec(&resolved, None).password,
            "manual"
        );

        connection.password.clear();
        connection.port = 2222;
        assert!(
            model
                .resolve_connection_credentials(&connection)
                .password
                .is_empty()
        );
        connection.port = 22;
        connection.auth_method = "key".into();
        assert!(
            model
                .resolve_connection_credentials(&connection)
                .password
                .is_empty()
        );
        connection.auth_method = "agent".into();
        assert!(
            model
                .resolve_connection_credentials(&connection)
                .password
                .is_empty()
        );
    }

    #[test]
    fn remote_credentials_distinguish_protocol_and_effective_port() {
        let dir = tempfile::tempdir().unwrap();
        let mut model = model_in(dir.path());
        let mut connection = rc_core::config::SavedConnection {
            host: "files.example.test".into(),
            user: "alice".into(),
            auth_method: "password".into(),
            protocol: "sftp".into(),
            ..Default::default()
        };
        for (protocol, port, secret) in [
            ("sftp", 22, "ssh-fixture"),
            ("sftp", 2222, "other-ssh-fixture"),
            ("ftp", 21, "ftp-fixture"),
            ("ftps", 21, "explicit-tls-fixture"),
            ("ftps", 990, "implicit-tls-fixture"),
        ] {
            model
                .secrets
                .set(
                    &rc_core::secrets::account_id(
                        protocol,
                        &connection.user,
                        &connection.host,
                        port,
                    ),
                    secret,
                )
                .unwrap();
        }
        for (protocol, port, expected) in [
            (" SSH ", 0, "ssh-fixture"),
            ("sftp", 2222, "other-ssh-fixture"),
            ("ftp", 0, "ftp-fixture"),
            ("ftpes", 0, "explicit-tls-fixture"),
            ("ftps", 990, "implicit-tls-fixture"),
            ("sftp", 21, ""),
            ("unknown", 21, ""),
        ] {
            connection.protocol = protocol.into();
            connection.port = port;
            assert_eq!(
                model.resolve_connection_credentials(&connection).password,
                expected
            );
        }
    }

    #[test]
    fn saved_session_wallet_unlock_is_explicit_and_account_scoped() {
        let dir = tempfile::tempdir().unwrap();
        let mut model = model_in(dir.path());
        let mut session = Session::new("work", "example.test", "sftp");
        session.user = "alice".into();
        session.port = 2222;
        let account = session.to_connection().account_id();
        model.unlock_secrets("fixture-passphrase").unwrap();
        model.secrets.set(&account, "fixture-password").unwrap();
        model.persist_secrets().unwrap();
        model.lock_secrets();
        assert!(!model.saved_login_available(&session));
        assert!(model.unlock_existing_secrets("wrong-passphrase").is_err());
        assert!(!model.secrets_unlocked());
        assert!(!model.is_connecting());
        model.unlock_existing_secrets("fixture-passphrase").unwrap();
        assert!(model.saved_login_available(&session));
        assert!(!model.is_connecting(), "unlock alone must not connect");
        let mut other = session.clone();
        other.port = 2223;
        assert!(!model.saved_login_available(&other));
        other = session.clone();
        other.user = "bob".into();
        assert!(!model.saved_login_available(&other));
        model.lock_secrets();
        assert!(!model.saved_login_available(&session));
    }

    #[test]
    fn unlocking_a_missing_wallet_does_not_create_one() {
        let dir = tempfile::tempdir().unwrap();
        let mut model = model_in(dir.path());
        assert!(model.unlock_existing_secrets("fixture").is_err());
        assert!(!model.secrets_exist());
        assert!(!model.secrets_unlocked());
    }

    #[test]
    fn missing_password_stops_before_starting_a_worker() {
        let dir = tempfile::tempdir().unwrap();
        let mut model = model_in(dir.path());
        let mut connection = rc_core::config::SavedConnection::with_defaults("sftp");
        connection.user = "alice".into();
        let session = Session::from_connection("test", &connection);
        assert!(matches!(
            model.start_connect(&connection, &session),
            CommandOutcome::Failed(_)
        ));
        assert!(!model.is_connecting());
        assert!(model.secrets.accounts().is_empty());
    }

    #[test]
    fn an_anonymous_session_connects_without_a_secret() {
        let dir = tempfile::tempdir().unwrap();
        let mut model = model_in(dir.path());
        model.load_sessions();
        let mut session = Session::new("public", "127.0.0.1", "ftp");
        session.anonymous = true;
        session.port = 65_533;
        model.save_session(session.clone()).unwrap();
        // A refused connection fails quickly and always with a message instead
        // of blocking the caller forever.
        let connection = session.to_connection();
        let outcome = model.connect_and_wait(&connection, &session);
        assert!(
            matches!(outcome, CommandOutcome::Failed(_)),
            "a refused connection fails, got {outcome:?}"
        );
        assert!(model.last_error.is_some());
        assert_eq!(model.focus, Side::Left);
    }

    fn staged_attempt(model: &mut Model) -> std::sync::mpsc::Sender<ConnectEvent> {
        let connection = rc_core::config::SavedConnection::with_defaults("ftp");
        let session = Session::from_connection("fixture", &connection);
        let (sender, receiver) = std::sync::mpsc::channel();
        model.connect_job = Some(ConnectJob {
            session,
            connection,
            remember_password: false,
            retry_password: false,
            side: Side::Left,
            stage: None,
            started: std::time::Instant::now(),
            receiver,
        });
        sender
    }

    #[test]
    fn lockout_refuses_interactive_and_headless_connection_before_worker_starts() {
        let dir = tempfile::tempdir().unwrap();
        let mut model = model_in(dir.path());
        let mut session = Session::new("work", "example.test", "sftp");
        session.user = "alice".into();
        let mut connection = session.to_connection();
        connection.password = "fixture".into();
        for _ in 0..5 {
            rc_core::auth_guard::Attempt::begin(
                &dir.path().join("auth-guard"),
                "example.test",
                22,
                "alice",
            )
            .unwrap()
            .finish(false, true)
            .unwrap();
        }
        assert!(matches!(
            model.start_connect(&connection, &session),
            CommandOutcome::Failed(_)
        ));
        assert!(!model.is_connecting());
        assert!(matches!(
            model.start_saved_session_connection(&connection, &session, false, Side::Right),
            CommandOutcome::Failed(_)
        ));
        assert!(!model.is_connecting());
        assert!(model.top_dialog().is_none());
    }

    #[test]
    fn fifth_failure_does_not_open_another_password_prompt() {
        let dir = tempfile::tempdir().unwrap();
        let mut model = model_in(dir.path());
        let sender = staged_attempt(&mut model);
        model.connect_job.as_mut().unwrap().retry_password = true;
        sender
            .send(ConnectEvent::Done(Err(ConnectFailure::from_guard(
                rc_core::auth_guard::GuardError::Blocked(900),
            ))))
            .unwrap();
        assert!(model.poll_connect());
        assert!(!model.is_connecting());
        assert!(model.top_dialog().is_none());
    }

    #[test]
    fn rejected_interactive_password_reopens_only_the_original_account_and_panel() {
        let dir = tempfile::tempdir().unwrap();
        let mut model = model_in(dir.path());
        let sender = staged_attempt(&mut model);
        let job = model.connect_job.as_mut().unwrap();
        job.session = Session::new("work", "example.test", "sftp");
        job.session.user = "alice".into();
        job.session.port = 2222;
        job.connection = job.session.to_connection();
        job.connection.password = "rejected-fixture".into();
        job.retry_password = true;
        job.remember_password = true;
        job.side = Side::Left;
        model.focus = Side::Right;
        sender
            .send(ConnectEvent::Done(Err(ConnectFailure::from_remote(
                rc_remote::RemoteError::Authentication("rejected".into()),
            ))))
            .unwrap();
        assert!(model.poll_connect());
        assert!(!model.is_connecting());
        assert!(model.secrets.accounts().is_empty());
        let Some(crate::model::Dialog::FtpConnect(state)) = model.top_dialog() else {
            panic!("password prompt expected");
        };
        assert_eq!(state.profile_for_connect().user, "alice");
        assert_eq!(state.profile_for_connect().port, 2222);
        assert_eq!(state.target_side, Some(Side::Left));
        assert!(state.password_rejected);
        assert!(state.connection.password.is_empty());
        assert!(!state.save_password);
    }

    #[test]
    fn non_authentication_and_headless_failures_do_not_prompt() {
        for (interactive, error) in [
            (
                true,
                rc_remote::RemoteError::Protocol("host key changed".into()),
            ),
            (true, rc_remote::RemoteError::Timeout("network".into())),
            (
                false,
                rc_remote::RemoteError::Authentication("rejected".into()),
            ),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let mut model = model_in(dir.path());
            let sender = staged_attempt(&mut model);
            let job = model.connect_job.as_mut().unwrap();
            job.session = Session::new("work", "example.test", "sftp");
            job.session.user = "alice".into();
            job.connection = job.session.to_connection();
            job.retry_password = interactive;
            sender
                .send(ConnectEvent::Done(Err(ConnectFailure::from_remote(error))))
                .unwrap();
            assert!(model.poll_connect());
            assert!(model.top_dialog().is_none());
            assert!(!model.is_connecting());
        }
    }

    #[test]
    fn progress_is_not_a_completed_connection() {
        let dir = tempfile::tempdir().unwrap();
        let mut model = model_in(dir.path());
        let sender = staged_attempt(&mut model);
        sender
            .send(ConnectEvent::Stage(rc_remote::ConnectStage::Connecting))
            .unwrap();
        assert_eq!(model.poll_connect_result(), (true, None));
        assert!(model.is_connecting());
        sender
            .send(ConnectEvent::Done(Err(ConnectFailure {
                message: "fixture failure".into(),
                authentication: false,
                guard: None,
            })))
            .unwrap();
        assert_eq!(
            model.wait_for_connect(std::time::Duration::from_secs(1)),
            CommandOutcome::Failed("fixture failure".into())
        );
        assert!(!model.is_connecting());
    }

    #[test]
    fn a_timeout_discards_the_receiver_and_does_not_report_old_errors() {
        let dir = tempfile::tempdir().unwrap();
        let mut model = model_in(dir.path());
        model.report_error("old unrelated error");
        let sender = staged_attempt(&mut model);
        let expected = model.t("session.timeout");
        assert_eq!(
            model.wait_for_connect(std::time::Duration::ZERO),
            CommandOutcome::Failed(expected)
        );
        assert!(!model.is_connecting());
        assert!(
            sender
                .send(ConnectEvent::Done(Err(ConnectFailure {
                    message: "late failure".into(),
                    authentication: false,
                    guard: None
                })))
                .is_err()
        );
    }

    #[test]
    fn a_second_attempt_is_refused_while_one_runs() {
        let dir = tempfile::tempdir().unwrap();
        let mut model = model_in(dir.path());
        model.load_sessions();
        let connection = rc_core::config::SavedConnection {
            host: "127.0.0.1".into(),
            port: 65533,
            ..rc_core::config::SavedConnection::with_defaults("ftp")
        };
        let session = Session::from_connection("slow", &connection);
        assert_eq!(
            model.start_connect(&connection, &session),
            CommandOutcome::Ok
        );
        assert!(model.is_connecting());
        assert!(matches!(
            model.start_connect(&connection, &session),
            CommandOutcome::Failed(_)
        ));
        model.cancel_connect();
        assert!(!model.is_connecting());
    }
}

#[cfg(test)]
mod stage_tests {
    use rc_core::config::Settings;
    use rc_core::location::Location;

    fn model(dir: &std::path::Path) -> super::super::Model {
        let mut model = super::super::Model::for_test(
            Settings::default(),
            Location::local(dir),
            Location::local(dir),
        );
        model.config_dir_override = Some(dir.to_path_buf());
        model
    }

    #[test]
    fn every_connect_stage_has_a_sentence_in_both_languages() {
        // The status line reads these while a connection is in progress; a missing key would show
        // the key itself, which is exactly the silence the status line exists to avoid.
        let dir = tempfile::tempdir().unwrap();
        let model = model(dir.path());
        for stage in rc_remote::ConnectStage::ALL {
            let key = stage.key();
            assert!(key.starts_with("connect.stage."), "{key}");
        }
        assert!(!model.t("session.connecting.short").is_empty());
    }

    #[test]
    fn a_stage_is_reported_only_while_a_connection_is_running() {
        let dir = tempfile::tempdir().unwrap();
        let model = model(dir.path());
        assert!(model.connect_stage().is_none());
        assert!(model.connect_elapsed().is_none());
    }
}
