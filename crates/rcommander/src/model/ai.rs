//! Choosing the language model (Phase 16.2).
//!
//! The provider is a plain HTTP client for a model server that already runs on the machine —
//! Ollama first, because it needs no account, no key and no network. Listing models is fast
//! (a few dozen milliseconds locally) so the dialog does it on open with a short timeout; a
//! *test question* goes through a model, which can take a minute while it loads, so that runs on
//! a worker thread and is collected by [`Model::poll_ai_test`].

use super::{CommandOutcome, Model};
use rc_core::providers::ProviderKind;
use rc_llm::{Model as LlmModel, Provider};
use rc_runtime::model_verification::{
    self, Progress, VerificationError, VerificationTask, VerifiedReply,
};
use std::time::Duration;

/// One answer from the model, shown in the dialog.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AiTestResult {
    pub model: String,
    pub content: String,
}

/// A model test running on a worker thread.
pub struct AiTestJob {
    task: VerificationTask<VerifiedReply, VerificationError>,
    model: String,
    baseline: rc_core::config::Agent,
    proxy: rc_core::network::ProxySettings,
    /// The provider this test dialed, so a failure names the right server.
    kind: ProviderKind,
    /// The endpoint this test dialed, so an observation it produced is recorded against the server that
    /// answered rather than whichever connection is configured when the answer arrives.
    endpoint: String,
}

pub fn verification_error_key(error: VerificationError) -> &'static str {
    match error {
        VerificationError::Busy => "ai.busy",
        VerificationError::UnsupportedEndpoint => "ai.test.endpoint",
        VerificationError::ProviderUnavailable => "ai.quick.unreachable",
        VerificationError::ProxyConfiguration => "ai.test.proxy_config",
        VerificationError::ProxyUnavailable => "ai.test.proxy_unavailable",
        VerificationError::ProxyAuthentication => "ai.test.proxy_auth",
        VerificationError::Tls => "ai.test.tls",
        VerificationError::ModelUnavailable => "ai.test.unavailable",
        VerificationError::MetadataUnavailable => "ai.test.metadata",
        VerificationError::LocalityUnknown => "ai.quick.locality",
        VerificationError::RemoteDenied => "ai.test.remote_denied",
        VerificationError::AmbiguousConnection | VerificationError::AmbiguousModel => {
            "ai.test.ambiguous"
        }
        VerificationError::DisabledConnection => "ai.quick.disabled_connection",
        VerificationError::DisabledModel => "ai.test.disabled",
        VerificationError::NoTextCapability => "ai.quick.no_text",
        VerificationError::ContextLimit => "ai.test.context",
        VerificationError::Quota => "ai.test.quota",
        VerificationError::LedgerUnavailable => "ai.quick.ledger",
        VerificationError::RateLimited => "ai.test.rate_limit",
        VerificationError::GenerationFailed => "ai.test.generation_failed",
        VerificationError::EmptyResponse => "ai.test.empty",
        VerificationError::Cancelled => "ai.stopped",
        VerificationError::TimedOut => "ai.test.timeout",
        VerificationError::Interrupted => "ai.test.interrupted",
        VerificationError::Stale => "ai.quick.stale",
    }
}

pub fn verification_progress_key(progress: Progress) -> &'static str {
    match progress {
        Progress::Inspecting | Progress::CheckingReadiness => "ai.test.inspecting",
        Progress::Waiting {
            loaded: Some(false),
        } => "ai.test.loading",
        Progress::Waiting { .. } => "ai.test.waiting",
        Progress::Responding => "ai.test.responding",
        Progress::Generating => "ai.test.generating",
    }
}

pub fn response_wait(seconds: u64) -> Duration {
    Duration::from_secs(seconds.clamp(1, 3600))
}

/// The provider name a repair message may use.
///
/// Setup and verification diagnostics are shared by every provider, so a message that
/// tells the owner how to repair a connection has to name the provider that is actually
/// configured. A Strata failure must never send someone to start Ollama.
pub fn provider_name(kind: ProviderKind) -> String {
    match kind {
        ProviderKind::Ollama => "Ollama".to_string(),
        ProviderKind::Strata => "Strata".to_string(),
        ProviderKind::LlamaCpp => "llama.cpp".to_string(),
        ProviderKind::DeepSeek => "DeepSeek".to_string(),
        ProviderKind::OllamaCloud => "Ollama Cloud".to_string(),
        ProviderKind::LocalMaxxer => "LocalMaxxer".to_string(),
        ProviderKind::OpenAiCompatible => "OpenAI-compatible".to_string(),
    }
}

/// The provider the settings currently dial.
pub fn configured_provider(agent: &rc_core::config::Agent) -> ProviderKind {
    ProviderKind::parse(&agent.provider_kind).unwrap_or_default()
}

/// Cache of the model list, so the dialog does not hit the server on every frame.
#[derive(Clone, Debug, Default)]
pub struct AiModelCache {
    pub models: Vec<LlmModel>,
    /// Why the last attempt failed, when it did.
    pub error: Option<String>,
    /// The URL the cache belongs to.
    pub url: String,
}

impl Model {
    /// The provider configured in the settings (or the one an embedder supplied).
    pub fn ai_provider(&self) -> Option<std::sync::Arc<dyn Provider>> {
        if let Some(provider) = &self.ai_provider {
            return Some(provider.clone());
        }
        self.legacy_provider(std::time::Duration::from_secs(5), None)
    }

    fn legacy_provider(
        &self,
        timeout: Duration,
        generation_timeout: Option<Duration>,
    ) -> Option<std::sync::Arc<dyn Provider>> {
        use rc_core::providers::{ProviderConnection, ProviderKind};
        let agent = &self.settings.agent;
        let kind = ProviderKind::parse(&agent.provider_kind)?;
        let mut connection = ProviderConnection {
            kind,
            ..ProviderConnection::new("default", &agent.provider_url)
        };
        if kind == ProviderKind::LocalMaxxer {
            connection.executable =
                Some(agent.provider_url.clone()).filter(|path| !path.trim().is_empty());
            connection.models_dir = rc_core::providers::default_localmaxxer_models_dir()
                .map(|path| path.to_string_lossy().to_string());
        }
        Some(self.build_connection_provider(&connection, timeout, generation_timeout))
    }

    /// Replace the provider (tests and future provider selection).
    pub fn set_ai_provider(&mut self, provider: Option<std::sync::Arc<dyn Provider>>) {
        self.verification_gate.cancel();
        self.cancel_ai_test();
        self.ai_provider = provider;
        self.ai_models = AiModelCache::default();
    }

    /// Refresh the cached model list; returns how many models the server offers.
    pub fn refresh_ai_models(&mut self) -> CommandOutcome {
        let Some(provider) = self.ai_provider() else {
            let message = self.t("ai.provider.unknown");
            self.ai_models = AiModelCache {
                models: Vec::new(),
                error: Some(message.clone()),
                url: self.settings.agent.provider_url.clone(),
            };
            self.report_error(&message);
            return CommandOutcome::Failed(message);
        };
        match provider.list_models() {
            Ok(models) => {
                self.ai_models = AiModelCache {
                    error: None,
                    url: provider.base_url().to_string(),
                    models,
                };
                // A fresh installation has no model chosen: take the first tool-capable one,
                // because that is what the agent panel needs.
                if self.settings.agent.model.is_empty()
                    && let Some(first) = self
                        .ai_models
                        .models
                        .iter()
                        .find(|model| model.supports_tools())
                        .or_else(|| self.ai_models.models.first())
                {
                    self.settings.agent.model = first.id.clone();
                    self.mark_settings_dirty();
                }
                let count = self.ai_models.models.len().to_string();
                let message = self.tf("ai.models.found", &[("count", &count)]);
                self.report(message);
                CommandOutcome::Ok
            }
            Err(error) => {
                let message = error.to_string();
                self.ai_models = AiModelCache {
                    models: Vec::new(),
                    error: Some(message.clone()),
                    url: provider.base_url().to_string(),
                };
                self.report_error(&message);
                CommandOutcome::Failed(message)
            }
        }
    }

    /// The cached list, refreshing it when empty.
    pub fn ai_models(&mut self) -> &[LlmModel] {
        if self.ai_models.models.is_empty()
            && self.ai_models.error.is_none()
            && self.ai_models.url.is_empty()
        {
            let _ = self.refresh_ai_models();
        }
        &self.ai_models.models
    }

    /// The model the agent would use, if one is configured.
    pub fn ai_model(&self) -> Option<&str> {
        let model = self.settings.agent.model.trim();
        if model.is_empty() { None } else { Some(model) }
    }

    /// Choose a model; refuses a name the server does not offer (unless the list is unknown).
    pub fn select_ai_model(&mut self, name: &str) -> bool {
        let name = name.trim();
        if name.is_empty() {
            return false;
        }
        if !self.ai_models.models.is_empty()
            && !self.ai_models.models.iter().any(|model| model.id == name)
        {
            return false;
        }
        self.settings.agent.model = name.to_string();
        self.mark_settings_dirty();
        true
    }

    /// Ask the selected model a trivial question in the background.
    pub fn test_ai_model(&mut self) -> CommandOutcome {
        let Some(model) = self.ai_model().map(|name| name.to_string()) else {
            return self.fail_ai_test("ai.model.none");
        };
        self.test_ai_model_named(&model)
    }

    /// Test a highlighted model without changing the persisted selection.
    pub fn test_ai_model_named(&mut self, model: &str) -> CommandOutcome {
        if self.is_testing_model() || self.verification_gate.is_busy() || self.chat_is_running() {
            let message = self.t("ai.busy");
            self.report_error(&message);
            return CommandOutcome::Failed(message);
        }
        let model = model.trim().to_string();
        self.last_ai_reply = None;
        self.last_ai_test_error = None;
        let wait = response_wait(self.settings.agent.response_wait_seconds);
        let provider = self
            .ai_provider
            .clone()
            .or_else(|| self.legacy_provider(model_verification::METADATA_TIMEOUT, Some(wait)));
        let Some(provider) = provider else {
            return self.fail_ai_test("ai.provider.unknown");
        };
        // Read before the worker takes ownership: a failure message has to name the
        // provider that was actually dialed, not the one some later setting picks.
        let kind = ProviderKind::parse(provider.kind()).unwrap_or_default();
        let endpoint = provider.base_url().to_string();
        if model.is_empty()
            || (!self.ai_models.models.is_empty()
                && !self.ai_models.models.iter().any(|entry| entry.id == model))
        {
            let message = self.tf("ai.model.unknown", &[("model", &model)]);
            self.last_ai_test_error = Some(message.clone());
            self.report_error(&message);
            return CommandOutcome::Failed(message);
        }
        let ledger = match model_verification::picker_binding(
            provider.as_ref(),
            &self.settings.agent,
            &model,
        ) {
            Ok(Some(_)) => match self.load_quota_ledger() {
                Ok(ledger) => Some(ledger),
                Err(_) => {
                    return self.fail_ai_test(verification_error_key(
                        VerificationError::LedgerUnavailable,
                    ));
                }
            },
            Ok(None) => None,
            Err(error) => return self.fail_ai_test(verification_error_key(error)),
        };
        let baseline = self.settings.agent.clone();
        let agent = baseline.clone();
        let selected = model.clone();
        let task = self.verification_gate.start(wait, move |run| {
            let mut ledger = ledger
                .as_ref()
                .map(|ledger| ledger.try_lock())
                .transpose()
                .map_err(|_| VerificationError::Busy)?;
            model_verification::test_highlighted(
                provider.as_ref(),
                &agent,
                &selected,
                ledger.as_deref_mut(),
                chrono::Local::now().timestamp(),
                run,
            )
        });
        let task = match task {
            Ok(task) => task,
            Err(error) => return self.fail_ai_test(verification_error_key(error)),
        };
        self.ai_test_job = Some(AiTestJob {
            task,
            model: model.clone(),
            baseline,
            proxy: self.settings.proxy.clone(),
            kind,
            endpoint,
        });
        self.report(self.tf("ai.testing", &[("model", &model)]));
        CommandOutcome::Ok
    }

    /// Store what the provider said about this model's weights, for the connection it was asked on.
    ///
    /// Only *evidence* is written: the disclosure rules and the classification order stay in
    /// [`rc_core::locality`], and a model that is not in the catalogue records nothing. The endpoint that
    /// answered is recorded with the answer, so a test that read its reply from a server the owner has
    /// since replaced is never applied to the new one.
    fn record_verified_locality(&mut self, reply: &VerifiedReply, endpoint: &str) {
        let Some(details) = reply.locality_evidence.as_ref() else {
            return;
        };
        let now = chrono::Local::now().timestamp();
        let catalog = &mut self.settings.agent.model_catalog;
        let Some((connection_id, provider_model)) = catalog
            .models
            .iter()
            .find(|model| model.id == reply.model)
            .map(|model| (model.connection_id.clone(), model.model_id.clone()))
        else {
            return;
        };
        if rc_core::providers::record_runtime_locality(
            catalog,
            &connection_id,
            &provider_model,
            endpoint,
            details.local_weights,
            now,
        ) {
            self.settings_dirty = true;
        }
    }

    fn fail_ai_test(&mut self, key: &str) -> CommandOutcome {
        let kind = configured_provider(&self.settings.agent);
        self.fail_ai_test_for(key, kind)
    }

    /// Report a failure, naming the provider whose transport failed.
    fn fail_ai_test_for(&mut self, key: &str, kind: ProviderKind) -> CommandOutcome {
        let provider = provider_name(kind);
        let message = self.tf(key, &[("provider", &provider)]);
        self.last_ai_reply = None;
        self.last_ai_test_error = Some(message.clone());
        self.report_error(&message);
        CommandOutcome::Failed(message)
    }

    /// Collect a finished test; returns true when the state changed.
    pub fn poll_ai_test(&mut self) -> bool {
        let Some(job) = self.ai_test_job.as_ref() else {
            return false;
        };
        let Some(outcome) = job.task.poll() else {
            return false;
        };
        let agent = &self.settings.agent;
        let stale = agent.provider_kind != job.baseline.provider_kind
            || agent.provider_url != job.baseline.provider_url
            || agent.model_catalog != job.baseline.model_catalog
            || agent.allow_remote_models != job.baseline.allow_remote_models
            || self.settings.proxy != job.proxy;
        let tested = job.kind;
        let observed_endpoint = job.endpoint.clone();
        self.ai_test_job = None;
        match outcome {
            _ if stale => {
                self.fail_ai_test(verification_error_key(VerificationError::Stale));
            }
            Ok(result) => {
                // The test is also the moment a provider states where its weights are. Recording it
                // keeps the locality a view shows current without a second request, and lets the
                // surfaces distinguish what configuration implies from what the provider confirmed.
                self.record_verified_locality(&result, &observed_endpoint);
                let result = AiTestResult {
                    model: result.model,
                    content: result.reply.content,
                };
                let content = result.content.trim().replace('\n', " ");
                let message = self.tf("ai.test.ok", &[("reply", &content)]);
                self.last_ai_reply = Some(result);
                self.report(message);
            }
            Err(error) => {
                self.fail_ai_test_for(verification_error_key(error), tested);
            }
        }
        true
    }

    /// Current probe target, observed phase, and elapsed time.
    pub fn ai_test_progress(&self) -> Option<(&str, Progress, u64)> {
        self.ai_test_job.as_ref().map(|job| {
            let (progress, elapsed) = job.task.progress();
            (job.model.as_str(), progress, elapsed.as_secs())
        })
    }

    /// Cancel the transport and retain the job until its worker exits.
    pub fn cancel_ai_test(&self) {
        if let Some(job) = &self.ai_test_job {
            job.task.cancel();
        }
    }

    /// True while a model test is running.
    pub fn is_testing_model(&self) -> bool {
        self.ai_test_job.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Model;
    use rc_core::config::Settings;
    use rc_core::location::Location;
    use rc_llm::{ChatReply, ChatRequest};

    /// A provider that answers from a fixed list, so the wiring can be tested offline.
    struct FakeProvider {
        models: Vec<LlmModel>,
        fail: Option<String>,
    }

    impl std::fmt::Debug for FakeProvider {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("FakeProvider")
        }
    }

    impl Provider for FakeProvider {
        fn kind(&self) -> &'static str {
            "ollama"
        }
        fn base_url(&self) -> &str {
            "http://127.0.0.1:11434"
        }
        fn list_models(&self) -> Result<Vec<LlmModel>, rc_llm::LlmError> {
            match &self.fail {
                Some(error) => Err(rc_llm::LlmError::new(error.clone())),
                None => Ok(self.models.clone()),
            }
        }
        fn model_details(
            &self,
            _model: &str,
        ) -> Result<Option<rc_llm::ModelDetails>, rc_llm::LlmError> {
            Ok(Some(rc_llm::ModelDetails {
                capabilities: vec!["completion".into()],
                local_weights: true,
            }))
        }
        fn chat(&self, request: &ChatRequest) -> Result<ChatReply, rc_llm::LlmError> {
            if let Some(error) = &self.fail {
                return Err(rc_llm::LlmError::new(error.clone()));
            }
            Ok(ChatReply {
                content: format!("OK from {}", request.model),
                model: request.model.clone(),
                done_reason: Some("stop".to_string()),
                prompt_tokens: Some(3),
                answer_tokens: Some(2),
                tool_calls: Vec::new(),
                reasoning: None,
            })
        }
    }

    fn model_in(dir: &std::path::Path) -> Model {
        let mut model = Model::for_test(
            Settings::default(),
            Location::local(dir),
            Location::local(dir),
        );
        model.config_dir_override = Some(dir.to_path_buf());
        model
    }

    fn two_models() -> Vec<LlmModel> {
        vec![
            LlmModel {
                id: "coder:7b".into(),
                size: Some(4_700_000_000),
                digest: None,
                parameters: Some("7.6B".into()),
                capabilities: vec!["completion".into(), "tools".into()],
                context_tokens: None,
            },
            LlmModel {
                id: "chat:3b".into(),
                size: None,
                digest: None,
                parameters: None,
                capabilities: vec!["completion".into()],
                context_tokens: None,
            },
        ]
    }

    #[test]
    fn listing_models_selects_a_tool_capable_one_by_default() {
        let dir = tempfile::tempdir().unwrap();
        let mut model = model_in(dir.path());
        model.set_ai_provider(Some(std::sync::Arc::new(FakeProvider {
            models: two_models(),
            fail: None,
        })));
        assert_eq!(model.refresh_ai_models(), super::CommandOutcome::Ok);
        assert_eq!(model.ai_models().len(), 2);
        assert_eq!(
            model.ai_model(),
            Some("coder:7b"),
            "the tool-capable model is picked when nothing is configured"
        );
        assert!(model.settings_dirty, "the choice is persisted");
    }

    #[test]
    fn a_model_can_be_chosen_and_an_unknown_one_refused() {
        let dir = tempfile::tempdir().unwrap();
        let mut model = model_in(dir.path());
        model.set_ai_provider(Some(std::sync::Arc::new(FakeProvider {
            models: two_models(),
            fail: None,
        })));
        model.refresh_ai_models();
        assert!(model.select_ai_model("chat:3b"));
        assert_eq!(model.ai_model(), Some("chat:3b"));
        assert!(!model.select_ai_model("does-not-exist"), "not offered");
        assert!(!model.select_ai_model("   "));
        assert_eq!(model.ai_model(), Some("chat:3b"), "the choice is unchanged");
    }

    #[test]
    fn a_server_that_does_not_answer_reports_why() {
        let dir = tempfile::tempdir().unwrap();
        let mut model = model_in(dir.path());
        model.set_ai_provider(Some(std::sync::Arc::new(FakeProvider {
            models: Vec::new(),
            fail: Some("cannot reach the server".to_string()),
        })));
        assert!(matches!(
            model.refresh_ai_models(),
            super::CommandOutcome::Failed(_)
        ));
        assert!(model.ai_models().is_empty());
        assert!(model.status.contains("cannot reach"), "{}", model.status);
    }

    #[test]
    fn testing_a_model_answers_in_the_background() {
        let dir = tempfile::tempdir().unwrap();
        let mut model = model_in(dir.path());
        model.set_ai_provider(Some(std::sync::Arc::new(FakeProvider {
            models: two_models(),
            fail: None,
        })));
        model.refresh_ai_models();
        assert_eq!(model.test_ai_model(), super::CommandOutcome::Ok);
        assert!(model.is_testing_model());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while std::time::Instant::now() < deadline && model.is_testing_model() {
            model.poll_ai_test();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(!model.is_testing_model());
        let reply = model.last_ai_reply.clone().expect("an answer arrived");
        assert!(reply.content.contains("OK from"), "{}", reply.content);
        assert!(model.status.contains("ai.test.ok"), "{}", model.status);
    }

    #[test]
    fn testing_a_highlighted_model_does_not_change_the_saved_choice() {
        let dir = tempfile::tempdir().unwrap();
        let mut model = model_in(dir.path());
        model.set_ai_provider(Some(std::sync::Arc::new(FakeProvider {
            models: two_models(),
            fail: None,
        })));
        model.refresh_ai_models();
        assert_eq!(model.ai_model(), Some("coder:7b"));
        assert_eq!(model.test_ai_model_named("chat:3b"), CommandOutcome::Ok);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while model.is_testing_model() {
            assert!(std::time::Instant::now() < deadline);
            model.poll_ai_test();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let reply = model.last_ai_reply.as_ref().unwrap();
        assert_eq!(reply.model, "chat:3b");
        assert_eq!(model.ai_model(), Some("coder:7b"));
        assert!(model.last_ai_test_error.is_none());
    }

    #[test]
    fn changing_the_binding_invalidates_a_picker_result() {
        let dir = tempfile::tempdir().unwrap();
        let mut model = model_in(dir.path());
        model.set_ai_provider(Some(std::sync::Arc::new(FakeProvider {
            models: two_models(),
            fail: None,
        })));
        assert_eq!(model.test_ai_model_named("chat:3b"), CommandOutcome::Ok);
        model.settings.agent.provider_url = "http://127.0.0.1:1".into();
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while model.is_testing_model() {
            assert!(std::time::Instant::now() < deadline);
            model.poll_ai_test();
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(model.last_ai_test_error.as_deref(), Some("ai.quick.stale"));
        assert!(model.last_ai_reply.is_none());
    }

    #[test]
    fn the_picker_cannot_test_through_a_disabled_catalogue_connection() {
        let dir = tempfile::tempdir().unwrap();
        let mut model = model_in(dir.path());
        model.set_ai_provider(Some(std::sync::Arc::new(FakeProvider {
            models: two_models(),
            fail: None,
        })));
        let mut connection =
            rc_core::providers::ProviderConnection::new("home", "http://127.0.0.1:11434");
        connection.enabled = false;
        model
            .settings
            .agent
            .model_catalog
            .connections
            .push(connection);
        model.test_ai_model_named("chat:3b");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while model.is_testing_model() {
            assert!(std::time::Instant::now() < deadline);
            model.poll_ai_test();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(model.last_ai_reply.is_none());
        assert!(model.last_ai_test_error.is_some());
    }

    #[test]
    fn failed_model_test_clears_old_reply_and_keeps_the_error() {
        let dir = tempfile::tempdir().unwrap();
        let mut model = model_in(dir.path());
        model.set_ai_provider(Some(std::sync::Arc::new(FakeProvider {
            models: two_models(),
            fail: Some("fixture request failed".into()),
        })));
        model.last_ai_reply = Some(AiTestResult {
            model: "old".into(),
            content: "old answer".into(),
        });
        assert_eq!(model.test_ai_model_named("chat:3b"), CommandOutcome::Ok);
        assert!(model.last_ai_reply.is_none());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while model.is_testing_model() {
            assert!(std::time::Instant::now() < deadline);
            model.poll_ai_test();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(model.last_ai_reply.is_none());
        assert_eq!(
            model.last_ai_test_error.as_deref(),
            Some("ai.test.generation_failed")
        );
    }

    #[test]
    fn a_successful_test_records_what_the_provider_said_about_its_weights() {
        // The distinction the settings view has to draw: after a test, the locality of that model is no
        // longer merely implied by configuration — the provider answered. It is recorded with the
        // endpoint that answered, so opening a view can show the current answer without a request.
        let dir = tempfile::tempdir().unwrap();
        let mut model = model_in(dir.path());
        model.set_ai_provider(Some(std::sync::Arc::new(FakeProvider {
            models: two_models(),
            fail: None,
        })));
        model.settings.agent.model_catalog = rc_core::model_catalog::ModelCatalog {
            connections: vec![rc_core::providers::ProviderConnection::new(
                "engine",
                "http://127.0.0.1:11434",
            )],
            models: vec![rc_core::model_catalog::ModelProfile {
                id: "chat:3b".into(),
                connection_id: "engine".into(),
                model_id: "chat:3b".into(),
                enabled: true,
                capabilities: [rc_core::model_catalog::Capability::Text]
                    .into_iter()
                    .collect(),
                ..rc_core::model_catalog::ModelProfile::default()
            }],
            ..rc_core::model_catalog::ModelCatalog::default()
        };
        // Before any test: the answer follows from configuration alone.
        let before = rc_core::providers::model_locality(
            &model.settings.agent.model_catalog,
            &model.settings.agent.model_catalog.models[0],
        );
        assert_eq!(
            before.freshness,
            rc_core::locality::Freshness::NeverObserved
        );
        assert_eq!(
            before.source,
            rc_core::locality::LocalitySource::LoopbackEndpoint
        );

        assert_eq!(model.test_ai_model_named("chat:3b"), CommandOutcome::Ok);
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while model.is_testing_model() {
            assert!(std::time::Instant::now() < deadline);
            model.poll_ai_test();
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            model.last_ai_test_error.is_none(),
            "{:?}",
            model.last_ai_test_error
        );
        let recorded = model.settings.agent.model_catalog.models[0]
            .runtime_locality
            .clone()
            .expect("the provider's answer is recorded");
        assert!(recorded.local_weights);
        assert_eq!(recorded.endpoint, "http://127.0.0.1:11434");
        assert!(model.settings_dirty, "the recorded evidence is persisted");
        let after = rc_core::providers::model_locality(
            &model.settings.agent.model_catalog,
            &model.settings.agent.model_catalog.models[0],
        );
        assert_eq!(
            after.source,
            rc_core::locality::LocalitySource::VerifiedLocalWeights
        );
        assert!(after.freshness.was_observed());
        assert!(after.locality.is_on_device());
    }

    #[test]
    fn recording_an_answer_for_a_model_the_catalogue_does_not_hold_writes_nothing() {
        // A test of a model that is not in the catalogue is a legitimate action; it must not invent an
        // entry or attach the answer to some other model.
        let dir = tempfile::tempdir().unwrap();
        let mut model = model_in(dir.path());
        model.set_ai_provider(Some(std::sync::Arc::new(FakeProvider {
            models: two_models(),
            fail: None,
        })));
        model.settings.agent.model_catalog = rc_core::model_catalog::ModelCatalog::default();
        assert_eq!(model.test_ai_model_named("chat:3b"), CommandOutcome::Ok);
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while model.is_testing_model() {
            assert!(std::time::Instant::now() < deadline);
            model.poll_ai_test();
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(model.settings.agent.model_catalog.models.is_empty());
    }

    #[test]
    fn testing_without_a_model_says_so() {
        let dir = tempfile::tempdir().unwrap();
        let mut model = model_in(dir.path());
        assert!(matches!(
            model.test_ai_model(),
            super::CommandOutcome::Failed(_)
        ));
    }
}
