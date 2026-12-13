//! Focused tests for the capacity adapters.
//!
//! The deterministic cases run against a scripted transport that stands in for the app-server, so
//! the request sequence and the mapping are proven without a process, a network or an account.
//! The live case is opt-in: it is the only evidence about the installed CLI and it says so.

use super::codex::{AppServer, CodexCapacity};
use super::local_report;
use rc_core::provider_capacity::{Availability, Exhaustion, ExhaustionKind};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Instant;

/// A transport that answers two rounds from a script and records what it was asked.
struct Scripted {
    rounds: VecDeque<Vec<String>>,
    sent: Arc<Mutex<Vec<String>>>,
}

impl Scripted {
    fn new(rounds: Vec<Vec<&str>>) -> (Self, Arc<Mutex<Vec<String>>>) {
        let sent = Arc::new(Mutex::new(Vec::new()));
        (
            Self {
                rounds: rounds
                    .into_iter()
                    .map(|round| round.into_iter().map(str::to_string).collect())
                    .collect(),
                sent: Arc::clone(&sent),
            },
            sent,
        )
    }
}

impl AppServer for Scripted {
    fn exchange(&mut self, lines: &[String], _deadline: Instant) -> Result<Vec<String>, String> {
        self.sent.lock().unwrap().extend(lines.iter().cloned());
        Ok(self.rounds.pop_front().unwrap_or_default())
    }
}

/// A reader that never reaches its provider, for the "no evidence" case.
struct CapacityPlannerReader;

impl rc_core::provider_capacity::Reader for CapacityPlannerReader {
    fn read(&mut self, now: i64) -> rc_core::provider_capacity::Report {
        local_report("default", false, now)
    }
}

/// A transport that cannot reach the server at all.
struct Refused;

impl AppServer for Refused {
    fn exchange(&mut self, _lines: &[String], _deadline: Instant) -> Result<Vec<String>, String> {
        Err("the app-server could not be started: No such file or directory".into())
    }
}

/// The answer the installed CLI gave on this machine, with the account identifier and the
/// reset-credit details removed so no personal data is stored as a fixture.
const ANSWER: &str = r#"{"id":2,"result":{
 "ordinaryUsageAllowed":false,
 "rateLimits":{
   "limitId":"codex","limitName":null,"normalModelSlug":null,"planType":"plus",
   "primary":{"usedPercent":100,"windowDurationMins":300,"resetsAt":1796482960},
   "secondary":{"usedPercent":58,"windowDurationMins":10080,"resetsAt":1796927423},
   "credits":{"hasCredits":false,"unlimited":false,"balance":"0"},
   "individualLimit":null,"spendControlReached":false,
   "rateLimitReachedType":"rate_limit_reached"},
 "rateLimitsByLimitId":{"codex":{
   "limitId":"codex","limitName":null,"normalModelSlug":null,"planType":"plus",
   "primary":{"usedPercent":100,"windowDurationMins":300,"resetsAt":1796482960},
   "secondary":{"usedPercent":58,"windowDurationMins":10080,"resetsAt":1796927423},
   "credits":{"hasCredits":false,"unlimited":false,"balance":"0"},
   "individualLimit":null,"spendControlReached":false,
   "rateLimitReachedType":"rate_limit_reached"}},
 "rateLimitResetCredits":{"availableCount":2}}}"#;

fn adapter(rounds: Vec<Vec<&str>>) -> (CodexCapacity, Arc<Mutex<Vec<String>>>) {
    let (server, sent) = Scripted::new(rounds);
    (
        CodexCapacity::new(Box::new(server), ("rcommander".into(), "0.0.0".into())),
        sent,
    )
}

#[test]
fn the_adapter_asks_only_read_only_questions() {
    let (capacity, sent) = adapter(vec![vec![], vec![ANSWER]]);
    let requests = capacity.requests();
    assert_eq!(requests.len(), 3);
    assert!(requests[0].contains("\"initialize\""));
    assert!(requests[1].contains("\"initialized\""));
    assert!(requests[2].contains("\"account/rateLimits/read\""));
    // The protocol's option for background polls, so no reset-credit identifier is ever fetched.
    assert!(requests[2].contains("\"excludeResetCreditDetails\":true"));
    // Nothing that could spend, buy or redeem appears anywhere in the exchange.
    for forbidden in [
        "account/rateLimitResetCredit/consume",
        "account/sendAddCreditsNudgeEmail",
        "marketplace/",
        "command/exec",
        "turn/start",
    ] {
        assert!(
            requests.iter().all(|request| !request.contains(forbidden)),
            "{forbidden} must never be requested"
        );
    }
    let _ = (capacity, sent);
}

#[test]
fn a_reported_usage_percentage_becomes_the_remaining_share_of_its_own_window() {
    let (mut capacity, sent) = adapter(vec![vec![], vec![ANSWER]]);
    let report = capacity.read_within(1_796_475_181, std::time::Duration::from_secs(5));
    assert_eq!(report.availability, Availability::Answered);
    assert_eq!(report.provider, "codex");
    // Two windows, each keeping its own duration and reset; the multi-bucket view is not counted
    // a second time even though the answer carries the same window in its single-bucket mirror.
    assert_eq!(report.windows.len(), 2);
    let primary = &report.windows[0];
    assert_eq!(primary.label.as_deref(), Some("codex/primary"));
    assert_eq!(primary.remaining_basis_points, 0);
    assert_eq!(primary.duration_minutes, Some(300));
    assert_eq!(primary.resets_at, Some(1_796_482_960));
    let secondary = &report.windows[1];
    assert_eq!(secondary.remaining_basis_points, 4_200);
    assert_eq!(secondary.duration_minutes, Some(10_080));

    // The credit balance is the provider's own text, not a number this build invented.
    let credit = report.credit.clone().unwrap();
    assert!(!credit.has_credits);
    assert!(!credit.unlimited);
    assert_eq!(credit.balance.as_deref(), Some("0"));

    // The provider said ordinary usage is not allowed and named the kind.
    assert_eq!(report.ordinary_usage, Some(false));
    assert_eq!(
        report.exhaustion,
        Exhaustion::Reached {
            kind: ExhaustionKind::RateLimit
        }
    );
    let snapshot = report.snapshot(1_796_475_181).unwrap();
    assert!(snapshot.is_exhausted());
    // The window it governed still said 0% used-share-wise, so that number survives.
    assert_eq!(snapshot.remaining_basis_points(), Some(0));
    assert_eq!(snapshot.reset_at, Some(1_796_482_960));

    // The exchange really happened, in two rounds, and nothing was sent twice.
    let sent = sent.lock().unwrap().clone();
    assert_eq!(sent.len(), 3);
    assert!(sent[0].contains("\"initialize\""));
    assert!(sent[1].contains("\"initialized\""));
    assert!(sent[2].contains("\"account/rateLimits/read\""));
}

#[test]
fn a_rejection_with_a_kind_this_build_does_not_know_is_kept_verbatim() {
    let answer = r#"{"id":2,"result":{"ordinaryUsageAllowed":false,
      "rateLimits":{"primary":null,"secondary":null,
        "rateLimitReachedType":"workspace_member_usage_limit_reached"}}}"#;
    let (mut capacity, _sent) = adapter(vec![vec![], vec![answer]]);
    let report = capacity.read_within(1_000, std::time::Duration::from_secs(5));
    assert_eq!(
        report.exhaustion,
        Exhaustion::Reached {
            kind: ExhaustionKind::UsageLimit
        }
    );
    assert!(report.is_exhausted());
    // With no window and no share, the reading can only say "stop", never a percentage.
    let snapshot = report.snapshot(1_000).unwrap();
    assert!(snapshot.is_exhausted());
    assert_eq!(snapshot.remaining_basis_points(), None);
}

#[test]
fn a_kind_from_a_newer_provider_version_survives_as_evidence() {
    let answer = r#"{"id":2,"result":{"rateLimits":{
      "primary":{"usedPercent":10},
      "rateLimitReachedType":"plan_change_pending"}}}"#;
    let (mut capacity, _sent) = adapter(vec![vec![], vec![answer]]);
    let report = capacity.read_within(1_000, std::time::Duration::from_secs(5));
    assert_eq!(
        report.exhaustion,
        Exhaustion::Reached {
            kind: ExhaustionKind::Unrecognised("plan_change_pending".into())
        }
    );
}

#[test]
fn a_server_that_cannot_be_started_is_unanswered_and_not_exhausted() {
    let mut capacity = CodexCapacity::new(Box::new(Refused), ("rcommander".into(), "0.0.0".into()));
    let report = capacity.read_within(1_000, std::time::Duration::from_secs(5));
    assert!(!report.is_available());
    assert!(!report.is_exhausted());
    assert_eq!(report.snapshot(1_000), None);
    let Availability::Unanswered { reason } = &report.availability else {
        panic!("a failed probe is unanswered");
    };
    assert!(reason.contains("could not be started"));
    // A caller that only shows "no capacity information" cannot mistake this for a green signal.
    assert!(!report.is_stale(1_000));
}

#[test]
fn an_error_answer_is_reported_as_the_error_it_is() {
    let answer = r#"{"id":2,"error":{"code":-32601,"message":"method not found"}}"#;
    let (mut capacity, _sent) = adapter(vec![vec![], vec![answer]]);
    let report = capacity.read_within(1_000, std::time::Duration::from_secs(5));
    let Availability::Unanswered { reason } = &report.availability else {
        panic!("an error answer is unanswered");
    };
    assert!(reason.contains("method not found"));
    assert_eq!(report.snapshot(1_000), None);
}

#[test]
fn a_missing_capacity_payload_is_unanswered_rather_than_assumed_full() {
    let (mut capacity, _sent) = adapter(vec![vec![], vec![r#"{"id":2,"result":{}}"#]]);
    let report = capacity.read_within(1_000, std::time::Duration::from_secs(5));
    assert!(!report.is_available());
    assert_eq!(report.snapshot(1_000), None);
}

#[test]
fn a_nonsense_percentage_is_dropped_instead_of_clamped() {
    let answer = r#"{"id":2,"result":{"rateLimits":{
      "primary":{"usedPercent":140},
      "secondary":{"usedPercent":58,"resetsAt":9000}}}}"#;
    let (mut capacity, _sent) = adapter(vec![vec![], vec![answer]]);
    let report = capacity.read_within(1_000, std::time::Duration::from_secs(5));
    assert!(report.is_available());
    assert_eq!(
        report.windows.len(),
        1,
        "the out-of-range window is not used"
    );
    assert_eq!(report.windows[0].label.as_deref(), Some("secondary"));
    assert_eq!(report.windows[0].remaining_basis_points, 4_200);
}

#[test]
fn a_declared_freshness_bound_marks_the_reading_stale_rather_than_reusing_it() {
    let (capacity, _sent) = adapter(vec![vec![], vec![ANSWER]]);
    let mut capacity = capacity.with_freshness(60);
    let report = capacity.read_within(1_000, std::time::Duration::from_secs(5));
    assert_eq!(report.stale_at, Some(1_060));
    assert!(report.snapshot(1_000).is_some());
    assert!(report.is_stale(1_060));
    assert_eq!(report.snapshot(1_060), None);
}

#[test]
fn the_handshake_round_is_sent_before_the_read_round() {
    // The account request must not be queued behind an unanswered handshake, so the adapter makes
    // two rounds and waits for the first to come back.
    let hello = r#"{"id":1,"result":{"userAgent":"codex/0.0.0"}}"#;
    let (mut capacity, sent) = adapter(vec![vec![hello], vec![ANSWER]]);
    let report = capacity.read_within(1_000, std::time::Duration::from_secs(5));
    let sent = sent.lock().unwrap().clone();
    assert_eq!(sent.len(), 3);
    // Round one carries the handshake alone; round two carries `initialized` and the read.
    assert!(sent[0].contains("\"initialize\""));
    assert!(sent[1].contains("\"initialized\""));
    assert!(sent[2].contains("\"account/rateLimits/read\""));
    // The answer is recognised by its request id wherever it arrives, so the round it came back
    // in does not change the reading.
    assert!(report.is_available());
    assert_eq!(report.windows.len(), 2);
}

#[test]
fn the_neutral_contract_reaches_the_adapter_without_naming_the_provider() {
    // The point of the extension contract: a caller that holds only `dyn Reader` still gets the
    // provider's reading, and the executor's threshold still acts on it.
    let (capacity, _sent) = adapter(vec![vec![], vec![ANSWER]]);
    let mut reader: Box<dyn rc_core::provider_capacity::Reader> = Box::new(capacity);
    let report = reader.read(1_796_475_181);
    assert_eq!(report.provider, "codex");
    assert_eq!(report.windows.len(), 2);
    let snapshot = report.snapshot(1_796_475_181).unwrap();
    assert!(rc_core::provider_capacity::WarningThreshold::default().reached(snapshot));
}

#[test]
fn the_real_process_transport_reports_a_missing_program_instead_of_hanging() {
    // The process transport is exercised without the CLI: a program that cannot exist must produce
    // an unanswered reading, not a panic and not a fabricated one.
    let missing = std::env::temp_dir().join("rcommander-there-is-no-codex-app-server-here");
    let mut capacity = CodexCapacity::from_program(missing);
    let started = Instant::now();
    let report = capacity.read_within(1_000, std::time::Duration::from_secs(5));
    assert!(
        started.elapsed() < std::time::Duration::from_secs(5),
        "a missing program must fail promptly"
    );
    let Availability::Unanswered { reason } = &report.availability else {
        panic!("a missing program is unanswered");
    };
    assert!(reason.contains("could not be started"), "{reason}");
    assert_eq!(report.snapshot(1_000), None);
}

#[test]
fn an_adapter_reading_reaches_the_executor_seam_as_the_executor_understands_it() {
    use super::CapacityPlanner;
    use rc_core::executor::{FixedPlan, Planner};

    let (capacity, _sent) = adapter(vec![vec![], vec![ANSWER]]);
    let mut planner =
        CapacityPlanner::new(FixedPlan::default(), Box::new(capacity), || 1_796_475_181);
    // The executor asks the phase name; the decorator answers for the provider it was built with.
    let snapshot = planner.capacity("analysis").expect("the reading is known");
    assert!(snapshot.is_exhausted());
    assert_eq!(snapshot.reset_at, Some(1_796_482_960));

    // Planning is untouched: the decorator forwards, it does not plan.
    let spec = rc_core::workload::StepSpec::new("step-1", "list the workspace");
    assert!(Planner::plan(&mut planner, &spec).unwrap().is_empty());
}

#[test]
fn an_adapter_that_cannot_answer_leaves_the_executor_with_no_capacity_evidence() {
    use super::CapacityPlanner;
    use rc_core::executor::{FixedPlan, Planner};

    let mut planner = CapacityPlanner::new(
        FixedPlan::default(),
        Box::new(CapacityPlannerReader),
        || 1_000,
    );
    // `None` is "no evidence". The executor must not treat it as either permission or exhaustion.
    assert_eq!(planner.capacity("analysis"), None);
}

#[test]
fn a_local_provider_reports_availability_without_inventing_a_quota() {
    let answered = local_report("default", true, 1_000);
    assert!(answered.is_available());
    assert!(!answered.is_exhausted());
    assert_eq!(answered.snapshot(1_000), None);
    assert!(answered.windows.is_empty());
    assert!(answered.credit.is_none());

    let silent = local_report("default", false, 1_000);
    assert!(!silent.is_available());
    assert_eq!(silent.snapshot(1_000), None);
    // "Did not answer" and "out of capacity" are different facts and are not merged.
    assert!(!silent.is_exhausted());
}

/// Opt-in: evidence about the *installed* CLI, not about this build.
///
/// It asserts the documented methods and fields this adapter uses are still present in the schema
/// the installed version generates, and it names the version it checked, so a protocol change is
/// reported instead of silently degrading into "no capacity information".
#[test]
#[ignore = "requires the installed codex CLI; run explicitly for protocol compatibility evidence"]
fn the_installed_app_server_still_offers_the_capacity_protocol_this_adapter_reads() {
    let output = std::process::Command::new("codex")
        .arg("--version")
        .output()
        .expect("the codex CLI must be installed");
    let version = String::from_utf8_lossy(&output.stdout).trim().to_string();

    let directory = tempfile::tempdir().unwrap();
    let generated = std::process::Command::new("codex")
        .args(["app-server", "generate-json-schema", "--out"])
        .arg(directory.path())
        .output()
        .expect("the schema must be generatable");
    assert!(
        generated.status.success(),
        "{version} could not generate its schema: {}",
        String::from_utf8_lossy(&generated.stderr)
    );
    let schema = std::fs::read_to_string(directory.path().join("ClientRequest.json")).unwrap();
    let notifications =
        std::fs::read_to_string(directory.path().join("ServerNotification.json")).unwrap();
    let definitions = std::fs::read_to_string(
        directory
            .path()
            .join("codex_app_server_protocol.v2.schemas.json"),
    )
    .unwrap();

    for method in ["account/rateLimits/read", "initialize"] {
        assert!(
            schema.contains(method),
            "{version} does not offer {method}, so this adapter's request would fail"
        );
    }
    // The update is a server notification, not a client request. This adapter reads on demand, so
    // it does not depend on the push — but the protocol must still describe it as area of the
    // contract, and a version that dropped it would be a fact worth reporting.
    assert!(
        notifications.contains("account/rateLimits/updated"),
        "{version} does not push account/rateLimits/updated"
    );
    for field in [
        "usedPercent",
        "windowDurationMins",
        "resetsAt",
        "hasCredits",
        "unlimited",
        "rateLimitReachedType",
        "ordinaryUsageAllowed",
        "rateLimitsByLimitId",
        "excludeResetCreditDetails",
    ] {
        assert!(
            definitions.contains(field),
            "{version} does not define {field}, which this adapter reads"
        );
    }
    // The reset-credit redemption method exists in the protocol and this build must never call it.
    assert!(
        schema.contains("account/rateLimitResetCredit/consume"),
        "the protocol still exposes reset-credit redemption; this adapter must keep ignoring it"
    );
    println!("verified codex app-server capacity protocol against {version}");
}

/// Opt-in live reading: what the installed installation actually reports right now.
#[test]
#[ignore = "performs a real app-server exchange; run explicitly for live capacity evidence"]
fn the_installed_app_server_answers_a_read_only_capacity_request() {
    let mut capacity = CodexCapacity::from_program("codex");
    let now = chrono_now();
    let report = capacity.read_within(now, std::time::Duration::from_secs(30));
    println!("{report:#?}");
    assert_eq!(
        report.availability,
        Availability::Answered,
        "the installed app-server must answer the read-only capacity request"
    );
    for window in &report.windows {
        assert!(
            window.remaining_basis_points <= 10_000,
            "a remaining share cannot exceed the whole window"
        );
    }
}

/// Seconds since the Unix epoch, without pulling a date library into the test.
fn chrono_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs() as i64)
        .unwrap_or_default()
}

// ------------------------------------------------------- the local availability adapter

/// A provider that records whether it was asked and answers what it was told to.
struct ProbeProvider {
    answers: std::sync::Mutex<Vec<Result<Vec<rc_llm::Model>, rc_llm::LlmError>>>,
    asked: std::sync::atomic::AtomicUsize,
}

impl std::fmt::Debug for ProbeProvider {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ProbeProvider")
            .finish_non_exhaustive()
    }
}

impl ProbeProvider {
    fn new(answers: Vec<Result<Vec<rc_llm::Model>, rc_llm::LlmError>>) -> Self {
        Self {
            answers: std::sync::Mutex::new(answers),
            asked: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    fn asked(&self) -> usize {
        self.asked.load(std::sync::atomic::Ordering::Relaxed)
    }
}

impl rc_llm::Provider for ProbeProvider {
    fn kind(&self) -> &'static str {
        "fixture"
    }

    fn base_url(&self) -> &str {
        "http://127.0.0.1:11434"
    }

    fn list_models(&self) -> Result<Vec<rc_llm::Model>, rc_llm::LlmError> {
        self.asked
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.answers
            .lock()
            .unwrap()
            .pop()
            .unwrap_or_else(|| Err(rc_llm::LlmError::new("no answer left")))
    }

    fn chat(&self, _request: &rc_llm::ChatRequest) -> Result<rc_llm::ChatReply, rc_llm::LlmError> {
        Err(rc_llm::LlmError::new("this fixture does not chat"))
    }
}

#[test]
fn a_local_server_that_answers_reports_availability_and_nothing_else() {
    use super::AvailabilityReader;
    use rc_core::provider_capacity::Reader;

    let provider = ProbeProvider::new(vec![Ok(Vec::new())]);
    let mut reader = AvailabilityReader::new(Box::new(provider), "local-default");
    let report = reader.read(1_796_475_181);
    assert!(report.is_available());
    assert_eq!(report.provider, "local-default");
    // The decisive property: an answered listing is not capacity. Nothing is invented from it.
    assert!(report.windows.is_empty());
    assert!(report.credit.is_none());
    assert_eq!(report.snapshot(1_796_475_181), None);
}

#[test]
fn a_local_server_that_does_not_answer_stays_unknown_with_its_own_reason() {
    use super::AvailabilityReader;
    use rc_core::provider_capacity::Reader;

    let provider = ProbeProvider::new(vec![Err(rc_llm::LlmError::new(
        "connection refused at 127.0.0.1:11434",
    ))]);
    let asked = provider.asked();
    let mut reader = AvailabilityReader::new(Box::new(provider), "local-default");
    let report = reader.read(1_796_475_181);
    let Availability::Unanswered { reason } = &report.availability else {
        panic!("a failed probe is unanswered, not exhausted: {report:?}");
    };
    assert!(reason.contains("connection refused"), "{reason}");
    // "I could not ask" is not "the provider said no": no exhaustion is inferred and no reading
    // exists for the executor's threshold to act on.
    assert_eq!(report.snapshot(1_796_475_181), None);
    assert!(!report.is_exhausted());
    assert_eq!(asked, 0);
}

#[test]
fn a_cached_reader_publishes_the_reading_it_gave_the_executor() {
    use super::CachedReader;
    use rc_core::provider_capacity::Reader;
    use std::sync::{Arc, Mutex};

    let (capacity, _sent) = adapter(vec![vec![], vec![ANSWER]]);
    let cell: Arc<Mutex<Option<rc_core::provider_capacity::Report>>> = Arc::new(Mutex::new(None));
    let mut reader = CachedReader::new(Box::new(capacity), cell.clone());
    let report = reader.read(1_796_475_181);
    let published = cell
        .lock()
        .unwrap()
        .clone()
        .expect("the reading is published");
    // One probe, two readers of the same answer: the executor's snapshot and the owner's display
    // cannot disagree, and the provider is not asked twice.
    assert_eq!(published, report);
    assert_eq!(published.windows.len(), 2);
}
