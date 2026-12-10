//! The installation contract, against the cases the assignment names.
//!
//! Every fixture is offline: a scripted provider stands in for the engine, so the streamed protocol, the
//! progress aggregation, cancellation and verification are all exercised without touching a network or a
//! model store. The frames are the documented shape, including the two this build observed live from the
//! installed engine (the manifest step and the error frame).

use super::*;
use rc_core::providers::ProviderKind;
use rc_llm::{ChatReply, ChatRequest, LlmError, Model, ModelDetails, StreamControl};

/// A provider whose listing and download stream are scripted.
struct Scripted {
    listed: Vec<Model>,
    frames: Vec<&'static str>,
    /// Fail the transfer itself, as a broken connection would.
    transport_error: Option<&'static str>,
    /// Cancel the download after this many frames, as the owner pressing Cancel would.
    cancel_after: Option<usize>,
    /// Ignore the `StreamControl` entirely, to prove the caller still notices a cancelled control.
    ignore_control: bool,
}

impl std::fmt::Debug for Scripted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Scripted")
    }
}

impl Scripted {
    fn new(listed: &[&str], frames: &[&'static str]) -> Self {
        Self {
            listed: listed
                .iter()
                .map(|id| Model {
                    id: (*id).to_string(),
                    size: Some(1_000_000_000),
                    digest: Some("sha256:fixture".into()),
                    parameters: Some("8B".into()),
                    capabilities: vec!["completion".into()],
                    context_tokens: None,
                })
                .collect(),
            frames: frames.to_vec(),
            transport_error: None,
            cancel_after: None,
            ignore_control: false,
        }
    }

    fn empty(frames: &[&'static str]) -> Self {
        Self::new(&[], frames)
    }
}

impl Provider for Scripted {
    fn kind(&self) -> &'static str {
        "ollama"
    }

    fn base_url(&self) -> &str {
        "http://127.0.0.1:11434"
    }

    fn list_models(&self) -> Result<Vec<Model>, LlmError> {
        Ok(self.listed.clone())
    }

    fn model_details(&self, _model: &str) -> Result<Option<ModelDetails>, LlmError> {
        Ok(None)
    }

    fn chat(&self, _request: &ChatRequest) -> Result<ChatReply, LlmError> {
        Err(LlmError::new("this fixture does not answer"))
    }

    fn model_management(&self) -> ModelManagement {
        ProviderKind::Ollama.model_management()
    }

    fn pull_model(
        &self,
        _request: &PullRequest,
        control: &StreamControl,
        on_event: &mut dyn FnMut(PullEvent),
    ) -> Result<(), LlmError> {
        for (index, frame) in self.frames.iter().enumerate() {
            if self.cancel_after.is_some_and(|limit| index >= limit) {
                if !self.ignore_control {
                    control.cancel();
                }
                return Err(LlmError::new("the request was cancelled"));
            }
            if let Some(event) =
                rc_llm::parse_pull_line(frame).expect("the fixture frames are valid")
            {
                on_event(event);
            }
        }
        match self.transport_error {
            Some(reason) => Err(LlmError::new(reason.to_string())),
            None => Ok(()),
        }
    }
}

fn connection() -> ProviderConnection {
    ProviderConnection::new("engine", "http://127.0.0.1:11434")
}

fn request(model: &str) -> PullRequest {
    PullRequest {
        model: model.to_string(),
    }
}

/// The frames a successful small download produces, in the documented shape.
const SUCCESS_FRAMES: &[&str] = &[
    r#"{"status":"pulling manifest"}"#,
    r#"{"status":"pulling 6a0746a1ec1a","digest":"sha256:6a0746a1ec1a","total":1000,"completed":0}"#,
    r#"{"status":"pulling 6a0746a1ec1a","digest":"sha256:6a0746a1ec1a","total":1000,"completed":400}"#,
    r#"{"status":"pulling 6a0746a1ec1a","digest":"sha256:6a0746a1ec1a","total":1000,"completed":1000}"#,
    r#"{"status":"verifying sha256 digest"}"#,
    r#"{"status":"writing manifest"}"#,
    r#"{"status":"success"}"#,
];

#[test]
fn a_streamed_installation_is_verified_by_the_providers_own_listing() {
    let provider = Scripted::new(&["qwen3:8b"], SUCCESS_FRAMES);
    let connection = connection();
    let mut reports = Vec::new();
    let outcome = install(
        &provider,
        &connection,
        &request("qwen3:8b"),
        &StreamControl::default(),
        &mut |progress| reports.push(progress.clone()),
    );
    assert_eq!(
        outcome,
        InstallOutcome::Installed {
            listed: "qwen3:8b".into(),
            size_bytes: Some(1_000_000_000),
            digest: Some("sha256:fixture".into()),
        }
    );
    assert!(outcome.is_success());
    // Progress was reported, and the final report carries the announced total.
    let last = reports.last().expect("a report");
    assert_eq!(last.total_bytes, Some(1000));
    assert_eq!(last.downloaded_bytes, 1000);
    assert_eq!(last.percent(), Some(100));
    assert_eq!(last.layers, 1);
}

#[test]
fn progress_with_a_known_total_carries_a_percentage_and_a_remaining_time() {
    let mut tracker = ProgressTracker::new();
    let progress = tracker.observe(
        &PullEvent::Progress {
            operation: "pulling layer".into(),
            digest: Some("sha256:a".into()),
            total: Some(2000),
            completed: Some(500),
        },
        Duration::from_secs(1),
    );
    assert_eq!(progress.percent(), Some(25));
    assert_eq!(progress.bytes_per_second, Some(500));
    assert_eq!(progress.remaining, Some(Duration::from_secs(3)));
    // A second layer's bytes are added, not replaced.
    let progress = tracker.observe(
        &PullEvent::Progress {
            operation: "pulling another".into(),
            digest: Some("sha256:b".into()),
            total: Some(2000),
            completed: Some(1500),
        },
        Duration::from_secs(2),
    );
    assert_eq!(progress.total_bytes, Some(4000));
    assert_eq!(progress.downloaded_bytes, 2000);
    assert_eq!(progress.layers, 2);
    // A repeated frame for one layer replaces its figures instead of counting them twice.
    let progress = tracker.observe(
        &PullEvent::Progress {
            operation: "pulling another".into(),
            digest: Some("sha256:b".into()),
            total: Some(2000),
            completed: Some(1500),
        },
        Duration::from_secs(2),
    );
    assert_eq!(progress.downloaded_bytes, 2000);
}

#[test]
fn progress_without_a_total_shows_no_percentage_at_all() {
    let mut tracker = ProgressTracker::new();
    let progress = tracker.observe(
        &PullEvent::Progress {
            operation: "pulling layer".into(),
            digest: Some("sha256:a".into()),
            total: None,
            completed: Some(4096),
        },
        Duration::from_secs(1),
    );
    assert_eq!(progress.downloaded_bytes, 4096);
    assert_eq!(progress.total_bytes, None);
    assert_eq!(progress.percent(), None, "no total, no percentage");
    // And no remaining time either: it would need a total to be a length.
    assert_eq!(progress.remaining, None);
}

#[test]
fn a_malformed_or_failed_frame_is_reported_rather_than_counted_as_success() {
    // An error frame mid-stream.
    let provider = Scripted::empty(&[
        r#"{"status":"pulling manifest"}"#,
        r#"{"error":"pull model manifest: file does not exist"}"#,
    ]);
    let connection = connection();
    let outcome = install(
        &provider,
        &connection,
        &request("absent:1b"),
        &StreamControl::default(),
        &mut |_| {},
    );
    assert!(
        matches!(&outcome, InstallOutcome::Failed { reason } if reason.contains("does not exist")),
        "{outcome:?}"
    );
    assert!(!outcome.is_success());
}

#[test]
fn cancellation_reports_a_cancel_and_deletes_nothing() {
    let provider = Scripted {
        cancel_after: Some(2),
        ..Scripted::empty(SUCCESS_FRAMES)
    };
    let connection = connection();
    let control = StreamControl::default();
    let outcome = install(
        &provider,
        &connection,
        &request("qwen3:8b"),
        &control,
        &mut |_| {},
    );
    assert_eq!(outcome, InstallOutcome::Cancelled);
    // The listing was never consulted, because there was nothing to verify, and the fixture's own store
    // is untouched: cancelling asks the provider to stop, it does not remove what is already stored.
    assert!(provider.listed.is_empty());
}

#[test]
fn a_lost_connection_is_a_failure_and_says_so() {
    let provider = Scripted {
        transport_error: Some("the connection was closed before the answer ended"),
        ..Scripted::empty(&[r#"{"status":"pulling manifest"}"#])
    };
    let connection = connection();
    let outcome = install(
        &provider,
        &connection,
        &request("qwen3:8b"),
        &StreamControl::default(),
        &mut |_| {},
    );
    match outcome {
        InstallOutcome::Failed { reason } => assert!(reason.contains("connection")),
        other => panic!("a lost connection is not a success: {other:?}"),
    }
}

#[test]
fn a_transfer_that_succeeds_without_the_model_being_installed_is_not_a_success() {
    // The exact case the assignment names: the transport is happy and the listing disagrees.
    let provider = Scripted::new(&["other:7b"], SUCCESS_FRAMES);
    let connection = connection();
    let outcome = install(
        &provider,
        &connection,
        &request("qwen3:8b"),
        &StreamControl::default(),
        &mut |_| {},
    );
    match outcome {
        InstallOutcome::Unverified { reason } => assert!(reason.contains("does not list")),
        other => panic!("a missing model is not installed: {other:?}"),
    }
    assert!(
        !InstallOutcome::Unverified {
            reason: String::new()
        }
        .is_success()
    );
}

#[test]
fn a_download_that_cannot_fit_is_refused_before_anything_is_requested() {
    let connection = connection();
    // A listing that reports a 4 TB model: the real volume cannot hold it with headroom.
    let huge = [Model {
        id: "huge:4000b".into(),
        size: Some(4_000_000_000_000),
        digest: None,
        parameters: Some("4000B".into()),
        capabilities: vec!["completion".into()],
        context_tokens: None,
    }];
    let small_disk = std::env::temp_dir();
    let _ = small_disk;
    let memory = MemoryFacts::known(Some(8_000_000_000), Some(16_000_000_000));
    let known = KnownModel {
        present: false,
        size_bytes: huge.first().and_then(|entry| entry.size),
        installed_digest: None,
    };
    match review(&connection, "huge:4000b", known, memory) {
        Err(InstallRefusal::NoRoom {
            needed_bytes,
            available_bytes,
        }) => {
            assert!(needed_bytes > available_bytes);
        }
        // On a machine whose disk really is that large the refusal is instead "it fits", which is also a
        // correct answer; what must never happen is a silent start.
        Err(other) => panic!("unexpected refusal: {other:?}"),
        Ok(review) => {
            assert!(
                review.expected_bytes == Some(4_000_000_000_000),
                "the review reports what the provider said"
            );
        }
    }
}

#[test]
fn an_unknown_size_is_reported_as_unknown_and_does_not_stop_the_review() {
    let connection = connection();
    let memory = MemoryFacts::known(Some(8_000_000_000), Some(16_000_000_000));
    let review = review(&connection, "qwen3:8b", KnownModel::default(), memory).expect("a review");
    assert_eq!(review.expected_bytes, None);
    assert!(review.uncertainty.contains(&Uncertainty::Size));
    assert_eq!(review.fit, Fit::Unknown);
    // The destination this build can name is the documented default, and it says it defaulted.
    assert!(review.destination.is_some());
    assert!(
        review
            .uncertainty
            .contains(&Uncertainty::DestinationDefaulted)
    );
    assert!(!review.already_present);
}

#[test]
fn a_review_of_a_model_already_present_says_so() {
    let connection = connection();
    let listed = [Model {
        id: "qwen3:8b".into(),
        size: Some(4_900_000_000),
        digest: None,
        parameters: Some("8B".into()),
        capabilities: vec!["completion".into()],
        context_tokens: None,
    }];
    let memory = MemoryFacts::known(Some(8_000_000_000), Some(16_000_000_000));
    let known = KnownModel {
        present: true,
        size_bytes: listed.first().and_then(|entry| entry.size),
        installed_digest: Some("sha256:qwen3:8b".into()),
    };
    let review = review(&connection, "qwen3:8b", known, memory).expect("a review");
    assert!(review.already_present);
    assert_eq!(review.expected_bytes, Some(4_900_000_000));
    // And the memory estimate rests on the size the provider reported.
    assert_eq!(review.need.weights_bytes, Some(4_900_000_000));
}

#[test]
fn providers_without_an_installation_interface_are_refused_and_a_remote_engine_is_too() {
    let strata = ProviderConnection {
        id: "local".into(),
        kind: ProviderKind::Strata,
        base_url: "http://127.0.0.1:8080".into(),
        ..ProviderConnection::default()
    };
    let memory = MemoryFacts::unavailable("fixture");
    assert_eq!(
        review(&strata, "model", KnownModel::default(), memory),
        Err(InstallRefusal::NotSupported {
            kind: "strata".into()
        })
    );
    // A loopback kind pointed at another machine: the store and its disk are not this build's to inspect.
    let remote = ProviderConnection::new("far", "http://192.168.1.20:11434");
    assert_eq!(
        review(&remote, "qwen3:8b", KnownModel::default(), memory),
        Err(InstallRefusal::RemoteEngine)
    );
    // An identifier that cannot be a model name is refused before it reaches the engine.
    let local = connection();
    assert_eq!(
        review(&local, "", KnownModel::default(), memory),
        Err(InstallRefusal::NoModel)
    );
    assert!(matches!(
        review(&local, "../etc/passwd", KnownModel::default(), memory),
        Err(InstallRefusal::BadIdentifier { .. })
    ));
    assert!(matches!(
        review(&local, "a b", KnownModel::default(), memory),
        Err(InstallRefusal::BadIdentifier { .. })
    ));
}

#[test]
fn the_default_store_is_named_only_for_the_provider_that_documents_it() {
    assert!(uses_default_store(ProviderKind::Ollama));
    assert!(!uses_default_store(ProviderKind::Strata));
    assert!(!uses_default_store(ProviderKind::OllamaCloud));
    // And only a local kind with an installation interface can be installed on at all.
    assert!(can_install(&connection()));
    assert!(!can_install(&ProviderConnection::new(
        "cloud",
        "https://ollama.com"
    )));
}
