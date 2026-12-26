//! Egress acceptance suite: allowed requests, refusals with zero network effect,
//! expiry, revocation, answer changes, redirect refusal and cancellation.

use super::*;
use crate::dns::{LookupPool, ResolveError};
use crate::egress::WebOperation;
use crate::egress::address::Zone;
use crate::egress::destination::{LogicalDestination, OriginScope, Scheme};
use crate::egress::grant::EgressGrant;
use crate::http::{ProxySettings, StreamControl};
use crate::proxy::Environment;
use rc_core::audit::{self, AuditLog, Verdict};
use rc_core::policy::Policy;
use std::io::{Read, Write};
use std::net::{IpAddr, IpAddr as Address, Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[test]
fn reviewed_inference_uses_only_its_own_request_budget() {
    let remote = Fixture::serve("HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}", 1);
    let broker = Arc::new(EgressBroker::new(
        policy(),
        Arc::new(crate::dns::SystemResolver),
    ));
    let destination = LogicalDestination::parse(&remote.url()).unwrap();
    let access = broker.approve_inference(destination, "fixture", 1).unwrap();
    broker
        .grant(
            EgressGrant::new(
                "unrelated",
                "unrelated inference",
                &[WebOperation::Inference],
            )
            .origin_url(&remote.url())
            .zones(&[Zone::Loopback]),
        )
        .unwrap();
    let control = StreamControl::default();
    let send = |body| {
        access.post(
            ProxySettings::Direct,
            &control,
            body,
            &RequestOptions::new(),
        )
    };
    assert!(send(r#"{"model":"other"}"#).is_err());
    assert_eq!(remote.connections(), 0);
    let body = r#"{"model":"fixture"}"#;
    let cancelled = StreamControl::default();
    cancelled.cancel();
    assert!(matches!(
        access.post(ProxySettings::Direct, &cancelled, body, &RequestOptions::new()),
        Err(EgressError::Denied(denial)) if matches!(denial.reason, DenialReason::Cancelled)
    ));
    assert_eq!(remote.connections(), 0);
    assert_eq!(send(body).unwrap().complete_limited(8).unwrap().status, 200);
    assert!(
        matches!(send(body), Err(EgressError::Denied(denial)) if matches!(denial.reason, DenialReason::GrantExhausted { .. }))
    );
    assert_eq!(remote.connections(), 1);
    access.revoke();
    assert!(send(body).is_err());
    remote.assert_no_connection();
}

fn inference_body_of_length(length: usize) -> String {
    let empty = serde_json::json!({"model":"fixture","pad":""}).to_string();
    assert!(length >= empty.len());
    let body = serde_json::json!({
        "model": "fixture",
        "pad": "x".repeat(length - empty.len())
    })
    .to_string();
    assert_eq!(body.len(), length);
    body
}

#[test]
fn reviewed_inference_default_limit_accepts_exactly_64_kib_and_refuses_one_more_byte() {
    let remote = Fixture::serve("HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}", 10);
    let broker = Arc::new(EgressBroker::new(
        policy(),
        Arc::new(crate::dns::SystemResolver),
    ));
    let destination = LogicalDestination::parse(&remote.url()).unwrap();
    let access = broker.approve_inference(destination, "fixture", 8).unwrap();
    assert_eq!(access.request_bytes_limit(), 64 * 1024);
    let control = StreamControl::default();
    for length in [64 * 1024 - 1, 64 * 1024] {
        let body = inference_body_of_length(length);
        let response = access
            .post(
                ProxySettings::Direct,
                &control,
                &body,
                &RequestOptions::new(),
            )
            .unwrap()
            .complete_limited(8)
            .unwrap();
        assert_eq!(response.status, 200);
    }
    assert_eq!(remote.connections(), 2);
    let over = inference_body_of_length(64 * 1024 + 1);
    assert!(
        access
            .post(
                ProxySettings::Direct,
                &control,
                &over,
                &RequestOptions::new()
            )
            .is_err()
    );
    assert_eq!(
        remote.connections(),
        2,
        "an over-limit request never opens a socket"
    );
    access.revoke();
}

#[test]
fn reviewed_inference_explicit_approval_allows_128_kib_and_1_mib_bounded_requests() {
    for (limit, accepted) in [(128 * 1024, 128 * 1024), (1024 * 1024, 1024 * 1024)] {
        let remote = Fixture::serve("HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}", 10);
        let broker = Arc::new(EgressBroker::new(
            policy(),
            Arc::new(crate::dns::SystemResolver),
        ));
        let destination = LogicalDestination::parse(&remote.url()).unwrap();
        let access = broker
            .approve_inference_with_limit(destination, "fixture", 4, limit)
            .unwrap();
        assert_eq!(access.request_bytes_limit(), limit);
        let control = StreamControl::default();
        let body = inference_body_of_length(accepted);
        assert_eq!(
            access
                .post(
                    ProxySettings::Direct,
                    &control,
                    &body,
                    &RequestOptions::new()
                )
                .unwrap()
                .complete_limited(8)
                .unwrap()
                .status,
            200
        );
        let over = inference_body_of_length(accepted + 1);
        assert!(
            access
                .post(
                    ProxySettings::Direct,
                    &control,
                    &over,
                    &RequestOptions::new()
                )
                .is_err()
        );
        assert_eq!(remote.connections(), 1);
        access.revoke();
    }
    let broker = Arc::new(EgressBroker::new(
        policy(),
        Arc::new(crate::dns::SystemResolver),
    ));
    let destination = LogicalDestination::parse("http://127.0.0.1:1/api/chat").unwrap();
    assert!(
        broker
            .approve_inference_with_limit(destination.clone(), "fixture", 1, 0)
            .is_err()
    );
    assert!(
        broker
            .approve_inference_with_limit(
                destination,
                "fixture",
                1,
                INFERENCE_MAX_REQUEST_BYTES + 1
            )
            .is_err()
    );
}

#[test]
fn explicit_inference_review_satisfies_network_question_but_not_policy_denial() {
    use rc_core::policy::{Grant, Operation};

    let remote = Fixture::serve("HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}", 1);
    let destination = LogicalDestination::parse(&remote.url()).unwrap();
    let broker = Arc::new(EgressBroker::new(
        Arc::new(Policy::restrictive()),
        Arc::new(crate::dns::SystemResolver),
    ));
    let access = broker
        .approve_inference(destination.clone(), "fixture", 1)
        .unwrap();
    assert_eq!(remote.connections(), 0);
    let control = StreamControl::default();
    let body = r#"{"model":"fixture"}"#;
    assert_eq!(
        access
            .post(
                ProxySettings::Direct,
                &control,
                body,
                &RequestOptions::new(),
            )
            .unwrap()
            .complete_limited(8)
            .unwrap()
            .status,
        200
    );
    access.revoke();
    assert_eq!(remote.connections(), 1);

    // Explicit revocation is a denial, not a question the new Yes can satisfy.
    let mut denied = Policy::restrictive();
    denied.grant(Grant::new("network", "revoked network", &[Operation::Network]).any_root());
    denied.revoke("network");
    let broker = Arc::new(EgressBroker::new(
        Arc::new(denied),
        Arc::new(crate::dns::SystemResolver),
    ));
    assert!(broker.approve_inference(destination, "fixture", 1).is_err());
    remote.assert_no_connection();
}

// ------------------------------------------------------------------ fixtures

/// A one-thread HTTP server that answers every connection with `response`.
struct Fixture {
    port: u16,
    connections: Arc<AtomicUsize>,
    handle: Option<std::thread::JoinHandle<()>>,
    listener: Arc<TcpListener>,
    stop: Arc<AtomicBool>,
}

impl Fixture {
    fn serve(response: &'static str, accept: usize) -> Fixture {
        let listener = Arc::new(TcpListener::bind("127.0.0.1:0").unwrap());
        let port = listener.local_addr().unwrap().port();
        listener.set_nonblocking(true).unwrap();
        let connections = Arc::new(AtomicUsize::new(0));
        let shared = Arc::clone(&listener);
        let counter = Arc::clone(&connections);
        let stop = Arc::new(AtomicBool::new(false));
        let shutdown = stop.clone();
        let handle = std::thread::spawn(move || {
            // Bounded: a test that never connects must not block the join below.
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            let mut served = 0;
            while served < accept
                && std::time::Instant::now() < deadline
                && !shutdown.load(Ordering::Acquire)
            {
                match shared.accept() {
                    Ok((mut socket, _)) => {
                        counter.fetch_add(1, Ordering::AcqRel);
                        served += 1;
                        // Accepted sockets inherit O_NONBLOCK on Windows; make the
                        // connection blocking before read timeouts are used.
                        socket.set_nonblocking(false).unwrap();
                        socket
                            .set_read_timeout(Some(Duration::from_secs(5)))
                            .unwrap();
                        // Drain the complete request (headers plus Content-Length body)
                        // before answering: on Windows closing a socket with unread
                        // request bytes resets the connection before the client reads
                        // the response, which made larger reviewed-body tests fail
                        // there even though the request was valid.
                        let mut request = Vec::new();
                        let mut buffer = [0_u8; 4096];
                        let mut header_end = None;
                        while request.len() < 1024 * 1024 * 2 && header_end.is_none() {
                            let Ok(read) = socket.read(&mut buffer) else {
                                break;
                            };
                            if read == 0 {
                                break;
                            }
                            request.extend_from_slice(&buffer[..read]);
                            header_end = request
                                .windows(4)
                                .position(|window| window == b"\r\n\r\n")
                                .map(|at| at + 4);
                        }
                        if let Some(header_end) = header_end {
                            let headers = String::from_utf8_lossy(&request[..header_end]);
                            let content_length = headers
                                .lines()
                                .find_map(|line| {
                                    line.to_ascii_lowercase()
                                        .strip_prefix("content-length:")
                                        .and_then(|value| value.trim().parse::<usize>().ok())
                                })
                                .unwrap_or(0);
                            let total = header_end.saturating_add(content_length);
                            while request.len() < total {
                                let Ok(read) = socket.read(&mut buffer) else {
                                    break;
                                };
                                if read == 0 {
                                    break;
                                }
                                request.extend_from_slice(&buffer[..read]);
                            }
                        }
                        let _ = socket.write_all(response.as_bytes());
                        let _ = socket.flush();
                    }
                    Err(_) => std::thread::sleep(Duration::from_millis(5)),
                }
            }
        });
        Fixture {
            port,
            connections,
            handle: Some(handle),
            listener,
            stop,
        }
    }

    fn url(&self) -> String {
        format!("http://127.0.0.1:{}/page", self.port)
    }

    fn connections(&self) -> usize {
        self.connections.load(Ordering::Acquire)
    }

    /// A connection attempted after the fixture is done running is still observable.
    fn assert_no_connection(&self) {
        self.listener.set_nonblocking(true).unwrap();
        assert!(
            self.listener.accept().is_err(),
            "an unauthorized connection reached the fixture"
        );
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

/// A listening socket with no server: any connection attempt is a failure.
struct Socket {
    listener: TcpListener,
    port: u16,
}

impl Socket {
    fn new() -> Socket {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        Socket { listener, port }
    }

    fn url(&self) -> String {
        format!("http://127.0.0.1:{}/page", self.port)
    }

    fn assert_no_connection(&self) {
        assert!(
            self.listener.accept().is_err(),
            "a refused request opened a socket"
        );
    }
}

/// A resolver that counts calls and answers with a scripted list.
fn counting_resolver(answer: Vec<SocketAddr>) -> (Arc<LookupPool>, Arc<AtomicUsize>) {
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&calls);
    let pool = LookupPool::scripted(1, 8, move |_, _| {
        counter.fetch_add(1, Ordering::AcqRel);
        Ok(answer.clone())
    })
    .unwrap();
    (Arc::new(pool), calls)
}

fn policy() -> Arc<Policy> {
    Arc::new(Policy::for_user_profile(None))
}

fn session(broker: &EgressBroker, operations: &[WebOperation]) -> CallerSession {
    broker.admit(CallerScope::new("agent:test").allowing(operations))
}

fn loopback_grant(id: &str, port: u16, operations: &[WebOperation]) -> EgressGrant {
    EgressGrant::new(id, "read a local fixture", operations)
        .origin(OriginScope::new(Scheme::Http, "127.0.0.1", port, "").unwrap())
        .zones(&[Zone::Loopback])
}

fn ip(text: &str) -> IpAddr {
    text.parse().unwrap()
}

// -------------------------------------------------------------------- tests

#[test]
fn an_allowed_request_reaches_the_approved_destination_and_is_recorded() {
    let fixture = Fixture::serve("HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nhello", 1);
    let broker = EgressBroker::new(policy(), Arc::new(LookupPool::new(1, 4).unwrap()));
    broker
        .grant(loopback_grant(
            "fixture",
            fixture.port,
            &[WebOperation::Fetch],
        ))
        .unwrap();
    let caller = session(&broker, &[WebOperation::Fetch]);
    let authorized = broker
        .authorize(
            &caller,
            EgressRequest::parse(WebOperation::Fetch, &fixture.url()).unwrap(),
        )
        .expect("authorized");
    assert_eq!(authorized.addresses(), &[ip("127.0.0.1")]);
    let response = authorized
        .get(ProxySettings::Direct, &StreamControl::default())
        .expect("response");
    assert_eq!(response.status, 200);
    assert_eq!(response.body, "hello");
    assert_eq!(fixture.connections(), 1);
}

#[test]
fn a_policy_denial_never_resolves_a_name_or_opens_a_socket() {
    let socket = Socket::new();
    let (resolver, calls) = counting_resolver(vec![SocketAddr::new(
        IpAddr::V4(Ipv4Addr::LOCALHOST),
        socket.port,
    )]);
    // The sandbox profile has no network grant at all.
    let restricted = Arc::new(Policy::restrictive());
    let broker = EgressBroker::new(restricted, resolver);
    broker
        .grant(
            EgressGrant::new("any", "p", &[WebOperation::Fetch])
                .origin_url("http://fixture.test/page")
                .zones(&[Zone::Public, Zone::Loopback]),
        )
        .unwrap();
    let caller = session(&broker, &[WebOperation::Fetch]);
    let denial = broker
        .authorize(
            &caller,
            EgressRequest::parse(WebOperation::Fetch, "http://fixture.test/page").unwrap(),
        )
        .expect_err("refused");
    // The sandbox profile has no network grant, so the existing policy engine
    // asks the user instead of granting it; the egress layer reports that and
    // stays silent on the network.
    assert!(
        matches!(
            denial.code(),
            "egress.deny.approval_required" | "agent.deny.no_grant"
        ),
        "{}",
        denial.code()
    );
    assert_eq!(denial.remedy().key(), "remedy.ask_user");
    assert_eq!(
        calls.load(Ordering::Acquire),
        0,
        "a denial must not resolve"
    );
    socket.assert_no_connection();
}

#[test]
fn an_unknown_caller_and_an_unpermitted_operation_are_refused_before_anything_else() {
    let socket = Socket::new();
    let (resolver, calls) = counting_resolver(vec![SocketAddr::new(
        IpAddr::V4(Ipv4Addr::LOCALHOST),
        socket.port,
    )]);
    let broker = EgressBroker::new(policy(), resolver);
    broker
        .grant(
            loopback_grant("fixture", socket.port, &[WebOperation::Fetch])
                .origin_url("http://fixture.test/page"),
        )
        .unwrap();
    // A session that was never admitted cannot be fabricated: the handle space is
    // owned by the broker, so an unregistered handle is simply unknown.
    let other = EgressBroker::new(policy(), Arc::new(LookupPool::new(1, 4).unwrap()));
    let foreign = session(&other, &[WebOperation::Fetch]);
    let denial = broker
        .authorize(
            &foreign,
            EgressRequest::parse(WebOperation::Fetch, &socket.url()).unwrap(),
        )
        .expect_err("refused");
    assert_eq!(denial.code(), "egress.deny.unknown_caller");

    // An admitted caller without the operation cannot borrow it from its grant.
    let read_only = session(&broker, &[WebOperation::Fetch]);
    let denial = broker
        .authorize(
            &read_only,
            EgressRequest::parse(WebOperation::Download, &socket.url()).unwrap(),
        )
        .expect_err("refused");
    assert_eq!(denial.code(), "egress.deny.caller_scope");
    assert_eq!(denial.remedy().key(), "remedy.stop");
    assert_eq!(calls.load(Ordering::Acquire), 0);
    socket.assert_no_connection();
}

#[test]
fn a_missing_grant_refuses_with_an_actionable_remedy_and_no_effect() {
    let socket = Socket::new();
    let (resolver, calls) = counting_resolver(vec![SocketAddr::new(
        IpAddr::V4(Ipv4Addr::LOCALHOST),
        socket.port,
    )]);
    let broker = EgressBroker::new(policy(), resolver);
    broker
        .grant(
            loopback_grant("elsewhere", 1, &[WebOperation::Fetch])
                .origin_url("http://127.0.0.1:2/other"),
        )
        .unwrap();
    let caller = session(&broker, &[WebOperation::Fetch]);
    let denial = broker
        .authorize(
            &caller,
            EgressRequest::parse(WebOperation::Fetch, &socket.url()).unwrap(),
        )
        .expect_err("refused");
    assert_eq!(denial.code(), "egress.deny.origin");
    assert_eq!(denial.remedy().key(), "remedy.request_grant");
    assert_eq!(calls.load(Ordering::Acquire), 0);
    socket.assert_no_connection();
}

#[test]
fn expiry_and_revocation_fail_closed() {
    let socket = Socket::new();
    let clock = Arc::new(Mutex::new(1_000_i64));
    let (resolver, calls) = counting_resolver(vec![SocketAddr::new(
        IpAddr::V4(Ipv4Addr::LOCALHOST),
        socket.port,
    )]);
    let shared_clock = Arc::clone(&clock);
    let request = || EgressRequest::parse(WebOperation::Fetch, &socket.url()).unwrap();

    let shared_resolver: Arc<dyn crate::dns::Resolver> = resolver.clone();
    let broker = EgressBroker::new(policy(), shared_resolver)
        .with_clock(Arc::new(move || *shared_clock.lock().unwrap()));
    broker
        .grant(loopback_grant("short", socket.port, &[WebOperation::Fetch]).until(1_005))
        .unwrap();
    let caller = session(&broker, &[WebOperation::Fetch]);
    assert!(broker.authorize(&caller, request()).is_ok());
    *clock.lock().unwrap() = 1_005;
    let denial = broker.authorize(&caller, request()).expect_err("expired");
    assert_eq!(denial.code(), "egress.deny.grant_expired");
    assert_eq!(denial.remedy().key(), "remedy.request_grant");

    // A separate broker for revocation: the refusal reason is reported for the
    // first matching grant in registration order, so one broker cannot state
    // both facts at once.
    let broker = EgressBroker::new(policy(), resolver);
    broker
        .grant(loopback_grant(
            "revocable",
            socket.port,
            &[WebOperation::Fetch],
        ))
        .unwrap();
    assert!(broker.revoke("revocable"));
    let caller = session(&broker, &[WebOperation::Fetch]);
    let denial = broker.authorize(&caller, request()).expect_err("revoked");
    assert_eq!(denial.code(), "egress.deny.grant_revoked");
    assert_eq!(denial.remedy().key(), "remedy.request_grant");
    // A literal destination never reaches a resolver, so the counting resolver
    // saw nothing even for the request that was authorized.
    assert_eq!(calls.load(Ordering::Acquire), 0);
    socket.assert_no_connection();
}

#[test]
fn a_grant_that_runs_out_of_requests_refuses_the_next_one() {
    let socket = Socket::new();
    let broker = EgressBroker::new(policy(), Arc::new(LookupPool::new(1, 4).unwrap()));
    broker
        .grant(loopback_grant("once", socket.port, &[WebOperation::Fetch]).requests(1))
        .unwrap();
    let caller = session(&broker, &[WebOperation::Fetch]);
    let request = || EgressRequest::parse(WebOperation::Fetch, &socket.url()).unwrap();
    drop(broker.authorize(&caller, request()).unwrap());
    let denial = broker.authorize(&caller, request()).expect_err("exhausted");
    assert_eq!(denial.code(), "egress.deny.requests");
    let summary = broker.grants().pop().unwrap();
    assert_eq!(summary.requests, 1);
    assert_eq!(summary.max_requests, Some(1));
}

#[test]
fn an_exhausted_grant_is_rejected_before_starting_dns() {
    let socket = Socket::new();
    let url = format!("http://fixture.test:{}/page", socket.port);
    let (resolver, calls) = counting_resolver(vec![SocketAddr::new(ip("127.0.0.1"), socket.port)]);
    let broker = EgressBroker::new(policy(), resolver);
    broker
        .grant(
            EgressGrant::new("one", "fixture", &[WebOperation::Fetch])
                .origin_url(&url)
                .zones(&[Zone::Loopback])
                .requests(1),
        )
        .unwrap();
    let caller = session(&broker, &[WebOperation::Fetch]);
    let request = || EgressRequest::parse(WebOperation::Fetch, &url).unwrap();
    drop(broker.authorize(&caller, request()).unwrap());
    assert_eq!(calls.load(Ordering::Acquire), 1);

    assert_eq!(
        broker.authorize(&caller, request()).unwrap_err().code(),
        "egress.deny.requests"
    );
    assert_eq!(
        calls.load(Ordering::Acquire),
        1,
        "exhaustion must be checked before DNS"
    );
    socket.assert_no_connection();
}

#[test]
fn a_mixed_or_changed_answer_is_refused_and_no_socket_is_opened() {
    let socket = Socket::new();
    let address = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), socket.port);
    // One public address and one loopback address: the whole answer is refused.
    let (resolver, _) = counting_resolver(vec![SocketAddr::new(ip("93.184.216.34"), 80), address]);
    let broker = EgressBroker::new(policy(), resolver);
    broker
        .grant(
            EgressGrant::new("public", "p", &[WebOperation::Fetch])
                .origin_url("https://example.test/page")
                .zones(&[Zone::Public]),
        )
        .unwrap();
    let caller = session(&broker, &[WebOperation::Fetch]);
    let denial = broker
        .authorize(
            &caller,
            EgressRequest::parse(WebOperation::Fetch, "https://example.test/page").unwrap(),
        )
        .expect_err("refused");
    assert_eq!(denial.code(), "egress.deny.zone");
    assert_eq!(denial.remedy().key(), "remedy.change_destination");
    socket.assert_no_connection();

    // A loopback answer for a public grant is refused the same way.
    let (resolver, _) = counting_resolver(vec![address]);
    let broker = EgressBroker::new(policy(), resolver);
    broker
        .grant(
            EgressGrant::new("public", "p", &[WebOperation::Fetch])
                .origin_url("http://loopback.test/page")
                .zones(&[Zone::Public]),
        )
        .unwrap();
    let caller = session(&broker, &[WebOperation::Fetch]);
    let denial = broker
        .authorize(
            &caller,
            EgressRequest::parse(WebOperation::Fetch, "http://loopback.test/page").unwrap(),
        )
        .expect_err("refused");
    assert_eq!(denial.code(), "egress.deny.zone");
    socket.assert_no_connection();
}

#[test]
fn one_grant_must_cover_the_entire_dns_answer() {
    let socket = Socket::new();
    let url = format!("http://fixture.test:{}/page", socket.port);
    let answers = vec![
        SocketAddr::new(ip("127.0.0.1"), socket.port),
        SocketAddr::new(ip("93.184.216.34"), socket.port),
    ];
    let (resolver, calls) = counting_resolver(answers);
    let broker = EgressBroker::new(policy(), resolver);
    let caller = session(&broker, &[WebOperation::Fetch]);
    let request = || EgressRequest::parse(WebOperation::Fetch, &url).unwrap();
    let grant = |id, zones: &[Zone]| {
        EgressGrant::new(id, "fixture", &[WebOperation::Fetch])
            .origin_url(&url)
            .zones(zones)
    };
    broker.grant(grant("local", &[Zone::Loopback])).unwrap();
    broker.grant(grant("public", &[Zone::Public])).unwrap();

    let denied = broker.authorize(&caller, request()).unwrap_err();
    assert_eq!(denied.code(), "egress.deny.zone");
    assert!(broker.grants().iter().all(|grant| grant.requests == 0));
    socket.assert_no_connection();

    broker
        .grant(grant("both", &[Zone::Loopback, Zone::Public]))
        .unwrap();
    let allowed = broker.authorize(&caller, request()).unwrap();
    assert_eq!(allowed.grant_id(), "both");
    assert_eq!(allowed.addresses(), &[ip("127.0.0.1"), ip("93.184.216.34")]);
    assert_eq!(calls.load(Ordering::Acquire), 2);
}

#[test]
fn grant_expiry_during_dns_is_checked_before_reserving_a_request() {
    use std::sync::atomic::AtomicI64;

    let socket = Socket::new();
    let addr = SocketAddr::new(ip("127.0.0.1"), socket.port);
    let clock = Arc::new(AtomicI64::new(100));
    let pool = LookupPool::scripted(1, 4, {
        let clock = clock.clone();
        move |_, _| {
            clock.store(101, Ordering::Release);
            Ok(vec![addr])
        }
    })
    .unwrap();
    let broker = EgressBroker::new(policy(), Arc::new(pool))
        .with_clock(Arc::new(move || clock.load(Ordering::Acquire)));
    let url = format!("http://fixture.test:{}/page", socket.port);
    broker
        .grant(
            EgressGrant::new("expiring", "fixture", &[WebOperation::Fetch])
                .origin_url(&url)
                .zones(&[Zone::Loopback])
                .until(101),
        )
        .unwrap();
    let caller = session(&broker, &[WebOperation::Fetch]);
    let denial = broker
        .authorize(
            &caller,
            EgressRequest::parse(WebOperation::Fetch, &url).unwrap(),
        )
        .unwrap_err();
    assert_eq!(denial.code(), "egress.deny.grant_expired");
    assert_eq!(broker.grants()[0].requests, 0);
    socket.assert_no_connection();
}

#[test]
fn blocked_dns_does_not_hold_the_grant_lock() {
    use std::sync::mpsc;

    let socket = Socket::new();
    let addr = SocketAddr::new(ip("127.0.0.1"), socket.port);
    let (started, wait_started) = mpsc::channel();
    let (release, wait_release) = mpsc::channel();
    let wait_release = Mutex::new(wait_release);
    let pool = LookupPool::scripted(1, 4, move |_, _| {
        started.send(()).unwrap();
        wait_release
            .lock()
            .unwrap()
            .recv_timeout(Duration::from_secs(4))
            .unwrap();
        Ok(vec![addr])
    })
    .unwrap();
    let broker = Arc::new(EgressBroker::new(policy(), Arc::new(pool)));
    let url = format!("http://fixture.test:{}/page", socket.port);
    broker
        .grant(
            EgressGrant::new("revocable", "fixture", &[WebOperation::Fetch])
                .origin_url(&url)
                .zones(&[Zone::Loopback]),
        )
        .unwrap();
    let caller = session(&broker, &[WebOperation::Fetch]);
    std::thread::scope(|scope| {
        let lookup = scope.spawn(|| {
            broker.authorize(
                &caller,
                EgressRequest::parse(WebOperation::Fetch, &url).unwrap(),
            )
        });
        wait_started.recv_timeout(Duration::from_secs(4)).unwrap();
        let (revoked, wait_revoked) = mpsc::channel();
        let broker_ref = &broker;
        scope.spawn(move || {
            let _ = revoked.send(broker_ref.revoke("revocable"));
        });
        let result = wait_revoked.recv_timeout(Duration::from_secs(1));
        release.send(()).unwrap();
        assert_eq!(result, Ok(true), "revocation waited for DNS");
        let denial = lookup.join().unwrap().unwrap_err();
        assert_eq!(denial.code(), "egress.deny.grant_revoked");
    });
    assert_eq!(broker.grants()[0].requests, 0);
    socket.assert_no_connection();
}

#[test]
fn a_changed_answer_between_authorization_and_dial_still_fails_closed() {
    // The authoritative answer says 127.0.0.1, which is approved.
    let socket = Socket::new();
    let approved = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), socket.port);
    let calls = AtomicUsize::new(0);
    let resolver = LookupPool::scripted(1, 4, move |_, port| {
        let address = if calls.fetch_add(1, Ordering::AcqRel) == 0 {
            approved
        } else {
            SocketAddr::new(ip("127.0.0.2"), port)
        };
        Ok(vec![address])
    })
    .unwrap();
    let broker = EgressBroker::new(policy(), Arc::new(resolver));
    broker
        .grant(
            loopback_grant("fixture", socket.port, &[WebOperation::Fetch])
                .origin_url("http://rebind.test/page"),
        )
        .unwrap();
    let caller = session(&broker, &[WebOperation::Fetch]);
    let authorized = broker
        .authorize(
            &caller,
            EgressRequest::parse(WebOperation::Fetch, "http://rebind.test/page").unwrap(),
        )
        .unwrap();
    assert_eq!(authorized.addresses(), &[ip("127.0.0.1")]);

    let error = authorized
        .get(ProxySettings::Direct, &StreamControl::default())
        .unwrap_err();
    assert_eq!(error.code(), "http.denied");
    socket.assert_no_connection();
}

#[test]
fn a_redirect_is_refused_with_sanitized_evidence_and_never_followed() {
    let fixture = Fixture::serve(
        "HTTP/1.1 302 Found\r\nLocation: http://169.254.169.254/latest/meta-data/?token=secret\r\nContent-Length: 0\r\n\r\n",
        1,
    );
    let directory = tempfile::tempdir().unwrap();
    let log = directory.path().join("audit.log");
    let broker = EgressBroker::new(policy(), Arc::new(LookupPool::new(1, 4).unwrap()))
        .with_audit(AuditLog::new(&log, true));
    broker
        .grant(loopback_grant(
            "fixture",
            fixture.port,
            &[WebOperation::Fetch],
        ))
        .unwrap();
    let caller = session(&broker, &[WebOperation::Fetch]);
    let authorized = broker
        .authorize(
            &caller,
            EgressRequest::parse(WebOperation::Fetch, &fixture.url()).unwrap(),
        )
        .unwrap();
    let error = authorized
        .get(ProxySettings::Direct, &StreamControl::default())
        .expect_err("redirect refused");
    let EgressError::Redirect { location, target } = error else {
        panic!("expected a redirect refusal, got {error:?}");
    };
    // The exact target is available only for explicit re-authorization; its
    // Debug form must stay sanitized because the query carries credentials.
    let target = target.expect("exact redirect target");
    assert_eq!(
        target.as_str(),
        "http://169.254.169.254/latest/meta-data/?token=secret"
    );
    assert!(!format!("{target:?}").contains("secret"));
    // The link-link metadata address is reported for the user to consider, but
    // never followed, and the query string is dropped from the evidence.
    assert!(
        location.starts_with("http://169.254.169.254/"),
        "{location}"
    );
    assert!(!location.contains("secret"), "{location}");
    assert_eq!(
        fixture.connections(),
        1,
        "the redirect must not be followed"
    );
    fixture.assert_no_connection();

    let events = broker.evidence();
    assert!(events.iter().any(|event| event.verdict == Verdict::Allowed));
    assert!(events.iter().any(|event| event.verdict == Verdict::Refused));
    assert!(audit::verify(&log).is_intact());
}

#[test]
fn cancellation_stops_the_request_without_a_new_connection() {
    let fixture = Fixture::serve("HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nhi", 1);
    let broker = EgressBroker::new(policy(), Arc::new(LookupPool::new(1, 4).unwrap()));
    broker
        .grant(loopback_grant(
            "fixture",
            fixture.port,
            &[WebOperation::Fetch],
        ))
        .unwrap();
    let caller = session(&broker, &[WebOperation::Fetch]);
    let authorized = broker
        .authorize(
            &caller,
            EgressRequest::parse(WebOperation::Fetch, &fixture.url()).unwrap(),
        )
        .unwrap();
    let control = StreamControl::default();
    control.cancel();
    let error = authorized
        .get(ProxySettings::Direct, &control)
        .expect_err("cancelled");
    assert_eq!(error.code(), "http.cancelled");
    fixture.assert_no_connection();
}

#[test]
fn delayed_dispatch_rechecks_expiry_revocation_replacement_and_session() {
    use std::sync::atomic::AtomicI64;

    for (change, expected) in [
        ("expire", "egress.deny.grant_expired"),
        ("revoke", "egress.deny.grant_revoked"),
        ("replace", "egress.deny.grant_changed"),
        ("end", "egress.deny.unknown_caller"),
    ] {
        let fixture = Fixture::serve("HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nhi", 1);
        let time = Arc::new(AtomicI64::new(100));
        let clock = time.clone();
        let broker = EgressBroker::new(policy(), Arc::new(LookupPool::new(1, 4).unwrap()))
            .with_clock(Arc::new(move || clock.load(Ordering::Acquire)));
        let grant = loopback_grant("fixture", fixture.port, &[WebOperation::Fetch]).until(101);
        broker.grant(grant.clone()).unwrap();
        let caller = session(&broker, &[WebOperation::Fetch]);
        let authorized = broker
            .authorize(
                &caller,
                EgressRequest::parse(WebOperation::Fetch, &fixture.url()).unwrap(),
            )
            .unwrap();
        match change {
            "expire" => time.store(101, Ordering::Release),
            "revoke" => assert!(broker.revoke("fixture")),
            "replace" => broker.replace_grant(grant).unwrap(),
            "end" => assert!(broker.end_session(&caller)),
            _ => unreachable!(),
        }
        let error = authorized
            .get(ProxySettings::Direct, &StreamControl::default())
            .unwrap_err();
        assert_eq!(error.code(), expected, "{change}");
        assert_eq!(fixture.connections(), 0);
        fixture.assert_no_connection();
    }
}

#[test]
fn a_fetch_reservation_cannot_send_a_post() {
    let fixture = Fixture::serve("HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nhi", 1);
    let broker = EgressBroker::new(policy(), Arc::new(LookupPool::new(1, 4).unwrap()));
    broker
        .grant(loopback_grant(
            "fixture",
            fixture.port,
            &[WebOperation::Fetch],
        ))
        .unwrap();
    let caller = session(&broker, &[WebOperation::Fetch]);
    let authorized = broker
        .authorize(
            &caller,
            EgressRequest::parse(WebOperation::Fetch, &fixture.url()).unwrap(),
        )
        .unwrap();
    let error = authorized
        .post_json(ProxySettings::Direct, "{}", &StreamControl::default())
        .unwrap_err();
    assert_eq!(error.code(), "egress.deny.method");
    assert_eq!(fixture.connections(), 0);
    fixture.assert_no_connection();
}

#[test]
fn an_unused_permit_releases_only_its_own_byte_reservation() {
    let socket = Socket::new();
    let broker = EgressBroker::new(policy(), Arc::new(LookupPool::new(1, 4).unwrap()));
    broker
        .grant(loopback_grant("fixture", socket.port, &[WebOperation::Fetch]).total_bytes(10))
        .unwrap();
    let caller = session(&broker, &[WebOperation::Fetch]);
    let authorize = |size| {
        broker.authorize(
            &caller,
            EgressRequest::parse(WebOperation::Fetch, &socket.url())
                .unwrap()
                .with_response_limit(size),
        )
    };
    let first = authorize(5).unwrap();
    let second = authorize(5).unwrap();
    assert_eq!(authorize(1).unwrap_err().code(), "egress.deny.bytes");
    drop(first);
    assert_eq!(authorize(6).unwrap_err().code(), "egress.deny.bytes");
    let third = authorize(5).unwrap();
    drop(second);
    drop(third);
    assert_eq!(broker.grants()[0].requests, 3);
    assert_eq!(broker.grants()[0].bytes_used, 0);
    socket.assert_no_connection();
}

#[test]
fn a_completed_download_binding_cannot_place_after_grant_replacement() {
    use rc_core::policy::{Grant, Operation};

    let fixture = Fixture::serve("HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\ndata", 1);
    let directory = tempfile::tempdir().unwrap();
    let mut policy = Policy::for_user_profile(None);
    policy.grant(
        Grant::new(
            "write",
            "fixture workspace",
            &[Operation::Write, Operation::Create],
        )
        .root(directory.path()),
    );
    let broker = EgressBroker::new(Arc::new(policy), Arc::new(LookupPool::new(1, 4).unwrap()));
    let grant = loopback_grant("artifact", fixture.port, &[WebOperation::Download]);
    broker.grant(grant.clone()).unwrap();
    let caller = session(&broker, &[WebOperation::Download]);
    let permit = broker
        .authorize(
            &caller,
            EgressRequest::parse(WebOperation::Download, &fixture.url()).unwrap(),
        )
        .unwrap();
    let access = permit.access();
    let body = permit
        .get(ProxySettings::Direct, &StreamControl::default())
        .unwrap()
        .body;
    assert_eq!(body, "data");
    broker.replace_grant(grant).unwrap();

    let path = directory.path().join("finished.bin");
    let result = broker.with_download_destination(
        &caller,
        Some(&access),
        &path,
        DownloadEffect::Create,
        || std::fs::write(&path, &body),
    );
    assert_eq!(result.unwrap_err().code(), "egress.deny.grant_changed");
    assert!(
        std::fs::read_dir(directory.path())
            .unwrap()
            .next()
            .is_none()
    );
    assert_eq!(broker.grants()[0].bytes_used, 4);
}

#[test]
fn a_truncated_body_counts_the_bytes_received() {
    let fixture = Fixture::serve("HTTP/1.1 200 OK\r\nContent-Length: 8\r\n\r\nabc", 1);
    let broker = EgressBroker::new(policy(), Arc::new(LookupPool::new(1, 4).unwrap()));
    broker
        .grant(loopback_grant("fixture", fixture.port, &[WebOperation::Fetch]).total_bytes(8))
        .unwrap();
    let caller = session(&broker, &[WebOperation::Fetch]);
    let authorize = |size| {
        broker.authorize(
            &caller,
            EgressRequest::parse(WebOperation::Fetch, &fixture.url())
                .unwrap()
                .with_response_limit(size),
        )
    };
    let error = authorize(8)
        .unwrap()
        .get(ProxySettings::Direct, &StreamControl::default())
        .unwrap_err();
    assert_eq!(error.code(), "http.protocol");
    assert_eq!(broker.grants()[0].bytes_used, 3);
    assert_eq!(authorize(6).unwrap_err().code(), "egress.deny.bytes");
    assert!(authorize(5).is_ok());
    assert_eq!(fixture.connections(), 1);
}

#[test]
fn revocation_during_transport_dns_cancels_before_connecting() {
    use std::sync::mpsc;

    let socket = Socket::new();
    let address = SocketAddr::new(ip("127.0.0.1"), socket.port);
    let (started, wait_started) = mpsc::channel();
    let (release, wait_release) = mpsc::channel();
    let wait_release = Mutex::new(wait_release);
    let calls = AtomicUsize::new(0);
    let resolver = LookupPool::scripted(1, 4, move |_, _| {
        if calls.fetch_add(1, Ordering::AcqRel) == 1 {
            started.send(()).unwrap();
            wait_release
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(4))
                .unwrap();
        }
        Ok(vec![address])
    })
    .unwrap();
    let broker = EgressBroker::new(policy(), Arc::new(resolver));
    let url = format!("http://fixture.test:{}/page", socket.port);
    broker
        .grant(
            EgressGrant::new("fixture", "fixture", &[WebOperation::Fetch])
                .origin_url(&url)
                .zones(&[Zone::Loopback]),
        )
        .unwrap();
    let caller = session(&broker, &[WebOperation::Fetch]);
    let request = EgressRequest::parse(WebOperation::Fetch, &url)
        .unwrap()
        .with_timeout(Duration::from_secs(2));
    let permit = broker.authorize(&caller, request).unwrap();
    let control = StreamControl::default();
    std::thread::scope(|scope| {
        let exchange = scope.spawn(|| permit.get(ProxySettings::Direct, &control));
        wait_started.recv_timeout(Duration::from_secs(4)).unwrap();
        assert!(broker.revoke("fixture"));
        release.send(()).unwrap();
        assert_eq!(
            exchange.join().unwrap().unwrap_err().code(),
            "http.cancelled"
        );
    });
    socket.assert_no_connection();
}

#[test]
fn a_response_over_the_byte_budget_is_refused() {
    let body = "x".repeat(2048);
    let response: &'static str = Box::leak(
        format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .into_boxed_str(),
    );
    let fixture = Fixture::serve(response, 1);
    let broker = EgressBroker::new(policy(), Arc::new(LookupPool::new(1, 4).unwrap()));
    broker
        .grant(loopback_grant("fixture", fixture.port, &[WebOperation::Fetch]).response_bytes(256))
        .unwrap();
    let caller = session(&broker, &[WebOperation::Fetch]);
    let authorized = broker
        .authorize(
            &caller,
            EgressRequest::parse(WebOperation::Fetch, &fixture.url())
                .unwrap()
                .with_response_limit(4096),
        )
        .unwrap();
    // The grant's ceiling wins over the request's larger limit.
    assert_eq!(authorized.budget().response_bytes, 256);
    let error = authorized
        .get(ProxySettings::Direct, &StreamControl::default())
        .expect_err("over budget");
    assert_eq!(error.code(), "http.budget");
}

#[test]
fn search_requires_publication_approval_and_uses_the_existing_dialog_path() {
    let socket = Socket::new();
    let (resolver, calls) = counting_resolver(vec![SocketAddr::new(
        IpAddr::V4(Ipv4Addr::LOCALHOST),
        socket.port,
    )]);
    let shared = Arc::new(Policy::for_user_profile(None));
    let broker = EgressBroker::new(Arc::clone(&shared), resolver);
    broker
        .grant(
            EgressGrant::new("search", "query a local index", &[WebOperation::Search])
                .origin_url("http://search.test/api")
                .zones(&[Zone::Loopback]),
        )
        .unwrap();
    let caller = session(&broker, &[WebOperation::Search]);
    let denial = broker
        .authorize(
            &caller,
            EgressRequest::parse(WebOperation::Search, "http://search.test/api/search?q=rust")
                .unwrap(),
        )
        .expect_err("approval required");
    assert_eq!(denial.code(), "egress.deny.approval_required");
    assert_eq!(denial.remedy().key(), "remedy.ask_user");
    assert_eq!(calls.load(Ordering::Acquire), 0);
    socket.assert_no_connection();

    // The existing policy mechanism grants it for this session; nothing else in
    // the egress layer changes.
    let mut relaxed = Policy::for_user_profile(None);
    relaxed.approve_for_session(rc_core::policy::Operation::Publish);
    let (resolver, _) = counting_resolver(vec![SocketAddr::new(
        IpAddr::V4(Ipv4Addr::LOCALHOST),
        socket.port,
    )]);
    let broker = EgressBroker::new(Arc::new(relaxed), resolver);
    broker
        .grant(
            EgressGrant::new("search", "query a local index", &[WebOperation::Search])
                .origin_url("http://search.test/api")
                .zones(&[Zone::Loopback]),
        )
        .unwrap();
    let caller = session(&broker, &[WebOperation::Search]);
    let authorized = broker
        .authorize(
            &caller,
            EgressRequest::parse(WebOperation::Search, "http://search.test/api/search?q=rust")
                .unwrap(),
        )
        .unwrap();
    assert_eq!(
        authorized.destination().request_target(),
        "/api/search?q=rust"
    );
}

#[test]
fn malformed_destinations_are_refused_with_a_fixable_reason() {
    let broker = EgressBroker::new(policy(), Arc::new(LookupPool::new(1, 4).unwrap()));
    let caller = session(&broker, &[WebOperation::Fetch]);
    for (url, code) in [
        (
            "http://user:secret@example.test/",
            "destination.credentials",
        ),
        ("file:///etc/passwd", "destination.unsupported_scheme"),
        ("example.test/page", "destination.missing_scheme"),
        ("http://example.test//x", "destination.invalid_path"),
        ("http://example.test:0/", "destination.invalid_port"),
    ] {
        let error = EgressRequest::parse(WebOperation::Fetch, url).unwrap_err();
        assert_eq!(error.code(), code, "{url}");
        // The refusal never echoes the credentials it refused.
        assert!(!error.to_string().contains("secret"), "{error}");
    }
    // A malformed destination that reaches the broker is reported as a denial.
    let denial = broker
        .authorize(
            &caller,
            EgressRequest::for_destination(
                WebOperation::Fetch,
                LogicalDestination::parse("http://example.test/").unwrap(),
            ),
        )
        .expect_err("no grant for example.test");
    assert_eq!(denial.code(), "egress.deny.no_grant");
    let _ = Scheme::Http;
}

#[test]
fn a_pinned_name_over_a_proxy_fails_closed() {
    // The transport cannot verify which address a proxy resolved, so a pinned
    // destination must not be sent through it.
    let socket = Socket::new();
    let (resolver, _) = counting_resolver(vec![SocketAddr::new(
        IpAddr::V4(Ipv4Addr::LOCALHOST),
        socket.port,
    )]);
    let broker = EgressBroker::new(policy(), resolver);
    broker
        .grant(
            loopback_grant("fixture", socket.port, &[WebOperation::Fetch])
                .origin_url("http://fixture.test/page"),
        )
        .unwrap();
    let caller = session(&broker, &[WebOperation::Fetch]);
    let authorized = broker
        .authorize(
            &caller,
            EgressRequest::parse(WebOperation::Fetch, "http://fixture.test/page").unwrap(),
        )
        .unwrap();
    let proxy = ProxySettings::manual("127.0.0.1:9", "").unwrap();
    let error = authorized
        .get(proxy, &StreamControl::default())
        .unwrap_err();
    assert_eq!(error.code(), "http.denied");
    socket.assert_no_connection();
}

#[test]
fn the_authorized_method_path_and_query_are_sent_on_the_wire() {
    use std::io::{BufRead, BufReader};

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(4);
        let mut stream = loop {
            match listener.accept() {
                Ok((stream, _)) => break stream,
                Err(error)
                    if error.kind() == std::io::ErrorKind::WouldBlock
                        && Instant::now() < deadline =>
                {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(error) => panic!("fixture connection: {error}"),
            }
        };
        stream
            .set_read_timeout(Some(Duration::from_secs(4)))
            .unwrap();
        let mut request = String::new();
        BufReader::new(&mut stream).read_line(&mut request).unwrap();
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nhi")
            .unwrap();
        request
    });
    let audit_dir = tempfile::tempdir().unwrap();
    let audit_path = audit_dir.path().join("egress.log");
    let broker = EgressBroker::new(policy(), Arc::new(LookupPool::new(1, 4).unwrap()))
        .with_audit(AuditLog::new(&audit_path, true));
    let url = format!("http://127.0.0.1:{port}/allowed/page?key=value");
    broker
        .grant(
            EgressGrant::new("fixture", "fixture", &[WebOperation::Fetch])
                .origin_url(&url)
                .zones(&[Zone::Loopback]),
        )
        .unwrap();
    let caller = session(&broker, &[WebOperation::Fetch]);
    let request = EgressRequest::parse(WebOperation::Fetch, &url).unwrap();
    let permit = broker.authorize(&caller, request).unwrap();
    assert_eq!(
        permit
            .get(ProxySettings::Direct, &StreamControl::default())
            .unwrap()
            .body,
        "hi"
    );
    assert_eq!(
        server.join().unwrap(),
        "GET /allowed/page?key=value HTTP/1.1\r\n"
    );
    let evidence = broker.evidence();
    assert_eq!(evidence.len(), 2);
    assert_eq!(evidence[0].verdict, Verdict::Allowed);
    assert_eq!(evidence[1].verdict, Verdict::Approved);
    assert!(
        evidence
            .iter()
            .all(|event| !event.target.contains("key=value"))
    );
    assert!(audit::verify(&audit_path).is_intact());
}

#[test]
fn evidence_never_contains_a_query_string_or_a_credential() {
    let socket = Socket::new();
    let (resolver, _) = counting_resolver(vec![SocketAddr::new(
        IpAddr::V4(Ipv4Addr::LOCALHOST),
        socket.port,
    )]);
    let directory = tempfile::tempdir().unwrap();
    let log = directory.path().join("audit.log");
    let broker = EgressBroker::new(policy(), resolver).with_audit(AuditLog::new(&log, true));
    broker
        .grant(
            EgressGrant::new("search", "query", &[WebOperation::Search])
                .origin_url("http://search.test/api")
                .zones(&[Zone::Loopback]),
        )
        .unwrap();
    let mut relaxed = Policy::for_user_profile(None);
    relaxed.approve_for_session(rc_core::policy::Operation::Publish);
    let broker = EgressBroker::new(Arc::new(relaxed), Arc::new(LookupPool::new(1, 4).unwrap()))
        .with_audit(AuditLog::new(&log, true));
    broker
        .grant(
            EgressGrant::new("search", "query", &[WebOperation::Search])
                .origin_url("http://search.test/api")
                .zones(&[Zone::Loopback]),
        )
        .unwrap();
    let caller = session(&broker, &[WebOperation::Search]);
    let _ = broker.authorize(
        &caller,
        EgressRequest::parse(
            WebOperation::Search,
            "http://search.test/api/search?q=private-project-name",
        )
        .unwrap(),
    );
    let text = std::fs::read_to_string(&log).unwrap_or_default();
    assert!(
        !text.contains("private-project-name"),
        "the query string must not be written to the audit log: {text}"
    );
    assert!(audit::verify(&log).is_intact());
}

#[test]
fn a_grant_without_destinations_cannot_be_registered() {
    let broker = EgressBroker::new(policy(), Arc::new(LookupPool::new(1, 4).unwrap()));
    assert_eq!(
        broker
            .grant(EgressGrant::new("empty", "nothing", &[WebOperation::Fetch]))
            .unwrap_err()
            .to_string(),
        "an egress grant needs at least one approved origin"
    );
    assert!(broker.grants().is_empty());
}

#[test]
fn the_same_grant_id_cannot_be_registered_twice() {
    let broker = EgressBroker::new(policy(), Arc::new(LookupPool::new(1, 4).unwrap()));
    let grant = loopback_grant("dup", 8080, &[WebOperation::Fetch]);
    broker.grant(grant.clone()).unwrap();
    assert_eq!(
        broker.grant(grant).unwrap_err().to_string(),
        "an egress grant with this id already exists"
    );
}

#[test]
fn replacing_a_grant_does_not_refill_its_budget() {
    let socket = Socket::new();
    let broker = EgressBroker::new(policy(), Arc::new(LookupPool::new(1, 4).unwrap()));
    broker
        .grant(loopback_grant("fixture", socket.port, &[WebOperation::Fetch]).requests(1))
        .unwrap();
    let caller = session(&broker, &[WebOperation::Fetch]);
    let request = || EgressRequest::parse(WebOperation::Fetch, &socket.url()).unwrap();
    drop(broker.authorize(&caller, request()).unwrap());
    broker
        .replace_grant(loopback_grant("fixture", socket.port, &[WebOperation::Fetch]).requests(5))
        .unwrap();
    let summary = broker.grants().pop().unwrap();
    assert_eq!(summary.requests, 1, "the counter survives a replacement");
    assert_eq!(summary.max_requests, Some(5));
}

#[test]
fn loopback_uses_the_same_broker_with_a_fixed_proxy_environment() {
    // A fixed environment naming a proxy makes a direct request fail closed
    // instead of quietly connecting without the user's proxy.
    let fixture = Fixture::serve("HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nhi", 1);
    let broker = EgressBroker::new(policy(), Arc::new(LookupPool::new(1, 4).unwrap()));
    broker
        .grant(loopback_grant(
            "fixture",
            fixture.port,
            &[WebOperation::Fetch],
        ))
        .unwrap();
    let caller = session(&broker, &[WebOperation::Fetch]);
    let authorized = broker
        .authorize(
            &caller,
            EgressRequest::parse(WebOperation::Fetch, &fixture.url()).unwrap(),
        )
        .unwrap();
    let environment = Environment::new(Some("proxy.test:8080".into()), None, String::new());
    let response = authorized
        .get_with_environment(
            ProxySettings::Environment,
            Some(environment),
            &StreamControl::default(),
        )
        .unwrap();
    // Loopback traffic never uses the hop, which is what keeps local work usable.
    assert_eq!(response.body, "hi");
    assert_eq!(fixture.connections(), 1);
}

#[test]
fn the_resolver_limit_is_reported_as_a_typed_failure() {
    // A pool with one worker and no queue refuses the second concurrent lookup.
    let (release, released) = std::sync::mpsc::channel::<()>();
    let released = Arc::new(Mutex::new(released));
    let pool = Arc::new(
        LookupPool::scripted(1, 0, move |_, _| {
            let released = released.lock().unwrap();
            let _ = released.recv_timeout(Duration::from_secs(2));
            Ok(vec![SocketAddr::new(ip("93.184.216.34"), 80)])
        })
        .unwrap(),
    );
    let broker = EgressBroker::new(policy(), pool);
    broker
        .grant(
            EgressGrant::new("public", "p", &[WebOperation::Fetch])
                .origin_url("https://example.test/")
                .zones(&[Zone::Public]),
        )
        .unwrap();
    let caller = session(&broker, &[WebOperation::Fetch]);
    let first = broker.authorize(
        &caller,
        EgressRequest::parse(WebOperation::Fetch, "https://example.test/")
            .unwrap()
            .with_timeout(Duration::from_millis(150)),
    );
    std::thread::sleep(Duration::from_millis(120));
    let second = broker.authorize(
        &caller,
        EgressRequest::parse(WebOperation::Fetch, "https://example.test/")
            .unwrap()
            .with_timeout(Duration::from_millis(150)),
    );
    let _ = first;
    assert_eq!(second.unwrap_err().code(), "dns.busy");
    release.send(()).unwrap();
}

#[test]
fn sanitized_evidence_keeps_the_shape_of_a_refusal() {
    assert_eq!(
        sanitize_for_evidence("https://example.test/a?token=secret"),
        "https://example.test/a?…"
    );
    assert_eq!(
        sanitize_for_evidence("https://user:pass@example.test/a"),
        "…@example.test/a"
    );
    assert_eq!(sanitize_for_evidence("not a url"), "not a url");
}

#[test]
fn a_loopback_fixture_needs_no_resolver_at_all() {
    let fixture = Fixture::serve("HTTP/1.1 200 OK\r\nContent-Length: 1\r\n\r\nx", 1);
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&calls);
    let pool = Arc::new(
        LookupPool::scripted(1, 4, move |_, _| {
            counter.fetch_add(1, Ordering::AcqRel);
            Err(ResolveError::Failed("must not be called".to_string()))
        })
        .unwrap(),
    );
    let broker = EgressBroker::new(policy(), pool);
    broker
        .grant(loopback_grant(
            "fixture",
            fixture.port,
            &[WebOperation::Fetch],
        ))
        .unwrap();
    let caller = session(&broker, &[WebOperation::Fetch]);
    let authorized = broker
        .authorize(
            &caller,
            EgressRequest::parse(WebOperation::Fetch, &fixture.url()).unwrap(),
        )
        .unwrap();
    authorized
        .get(ProxySettings::Direct, &StreamControl::default())
        .unwrap();
    assert_eq!(calls.load(Ordering::Acquire), 0);
    // A literal address also resolves without the resolver.
    let _: Address = ip("127.0.0.1");
    let _: TcpStream = {
        // Sanity: the fixture really is a TCP endpoint.
        TcpStream::connect(("127.0.0.1", fixture.port)).unwrap()
    };
}

// ------------------------------------------- independent-review regressions

/// A path-scoped grant must not be walkable with `.` or `..` segments.
///
/// The original finding: `OriginScope::permits` compares a literal prefix on
/// segment boundaries, and neither the parser nor the matcher rejected a
/// dot segment. A grant for `/docs` therefore also permitted `/docs/../admin`,
/// which every mainstream server normalizes to `/admin` — a request outside the
/// destination the owner approved.
#[test]
fn a_dot_segment_cannot_escape_a_path_scoped_grant() {
    let socket = Socket::new();
    let scope = OriginScope::new(Scheme::Http, "127.0.0.1", socket.port, "/docs").unwrap();
    assert!(!scope.permits(&LogicalDestination::parse(&socket.url()).unwrap()));

    for escape in [
        format!("http://127.0.0.1:{}/docs/../admin", socket.port),
        format!("http://127.0.0.1:{}/docs/..", socket.port),
        format!("http://127.0.0.1:{}/docs/./admin", socket.port),
        format!("http://127.0.0.1:{}/docs/%2e%2e/admin", socket.port),
        format!("http://127.0.0.1:{}/docs/%2E%2E/admin", socket.port),
        format!("http://127.0.0.1:{}/docs/.%2e/admin", socket.port),
        format!("http://127.0.0.1:{}/docs/page/../../admin", socket.port),
        format!("http://127.0.0.1:{}/docs/../docs/page", socket.port),
    ] {
        assert!(
            LogicalDestination::parse(&escape).is_err(),
            "{escape} must be refused as an ambiguous destination"
        );
    }
    // The approved destination itself still parses, and a segment that merely
    // contains dots is not a dot segment.
    assert!(
        LogicalDestination::parse(&format!("http://127.0.0.1:{}/docs/page", socket.port)).is_ok()
    );
    assert!(
        LogicalDestination::parse(&format!("http://127.0.0.1:{}/docs/v1.0.0/x", socket.port))
            .is_ok()
    );
    socket.assert_no_connection();
}

/// The same rule at the grant boundary: an approved scope cannot be widened by
/// authorizing a request that normalizes outside it.
#[test]
fn an_authorized_request_carries_no_dot_segment() {
    let fixture = Fixture::serve("HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok", 1);
    let broker = EgressBroker::new(policy(), Arc::new(LookupPool::new(1, 4).unwrap()));
    broker
        .grant(
            EgressGrant::new("scoped", "read one page", &[WebOperation::Fetch])
                .origin(OriginScope::new(Scheme::Http, "127.0.0.1", fixture.port, "/docs").unwrap())
                .zones(&[Zone::Loopback])
                .requests(4),
        )
        .unwrap();
    let caller = session(&broker, &[WebOperation::Fetch]);

    let approved = format!("http://127.0.0.1:{}/docs/page", fixture.port);
    let authorized = broker
        .authorize(
            &caller,
            EgressRequest::parse(WebOperation::Fetch, &approved).unwrap(),
        )
        .expect("the approved path is authorized");
    assert_eq!(authorized.destination().path(), "/docs/page");

    for escape in [
        format!("http://127.0.0.1:{}/docs/../admin", fixture.port),
        format!("http://127.0.0.1:{}/docs/%2E%2E/admin", fixture.port),
    ] {
        assert!(
            EgressRequest::parse(WebOperation::Fetch, &escape).is_err(),
            "{escape} must not become a request"
        );
    }
    assert_eq!(fixture.connections(), 0);
}

/// Requests, bytes and the remaining budget of one registered grant.
fn grant_state(broker: &EgressBroker) -> (u64, u64, Option<u64>) {
    let inner = lock(&broker.inner);
    let state = &inner.grants[0];
    (
        state.requests(),
        state.bytes_used(),
        state.remaining_bytes(),
    )
}

/// Settlement is exactly-once even if an internal caller settles twice.
#[test]
fn settlement_is_idempotent_under_repeated_finish() {
    let fixture = Fixture::serve("HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nhello", 1);
    let broker = EgressBroker::new(policy(), Arc::new(LookupPool::new(1, 4).unwrap()));
    broker
        .grant(
            loopback_grant("fixture", fixture.port, &[WebOperation::Fetch])
                .requests(4)
                .total_bytes(1024),
        )
        .unwrap();
    let caller = session(&broker, &[WebOperation::Fetch]);
    let mut authorized = broker
        .authorize(
            &caller,
            EgressRequest::parse(WebOperation::Fetch, &fixture.url())
                .unwrap()
                .with_response_limit(64),
        )
        .expect("authorized");
    assert!(
        authorized
            .begin(Method::Get, &StreamControl::default())
            .is_ok()
    );
    let inner = Arc::clone(&authorized.inner);
    let mut guard = lock(&inner);
    authorized.settle(&mut guard, Some(200), 5, 0, None, "");
    let after_first = (guard.grants[0].requests(), guard.grants[0].bytes_used());
    let remaining_first = guard.grants[0].remaining_bytes();
    authorized.settle(&mut guard, Some(200), 5, 0, None, "");
    assert_eq!(
        (guard.grants[0].requests(), guard.grants[0].bytes_used()),
        after_first,
        "a repeated settle must not charge the grant twice"
    );
    assert_eq!(
        guard.grants[0].remaining_bytes(),
        remaining_first,
        "a repeated settle must not release another caller's reservation"
    );
    assert_eq!(after_first, (1, 5));
}

/// A response that is dropped before it is read still settles its reservation.
#[test]
fn an_unread_response_charges_its_reserved_ceiling_once() {
    let fixture = Fixture::serve("HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nhello", 1);
    let broker = EgressBroker::new(policy(), Arc::new(LookupPool::new(1, 4).unwrap()));
    broker
        .grant(
            loopback_grant("fixture", fixture.port, &[WebOperation::Fetch])
                .requests(4)
                .total_bytes(1024),
        )
        .unwrap();
    let caller = session(&broker, &[WebOperation::Fetch]);

    // A permit that is never dispatched releases its byte reservation but keeps
    // the request debit.
    let authorized = broker
        .authorize(
            &caller,
            EgressRequest::parse(WebOperation::Fetch, &fixture.url())
                .unwrap()
                .with_response_limit(64),
        )
        .expect("authorized");
    assert_eq!(authorized.budget().response_bytes, 64);
    assert_eq!(grant_state(&broker), (1, 0, Some(1024 - 64)));
    drop(authorized);
    assert_eq!(
        grant_state(&broker),
        (1, 0, Some(1024)),
        "an abandoned permit releases its reservation and keeps the request debit"
    );

    // A response that was opened but never read is charged its ceiling once.
    let authorized = broker
        .authorize(
            &caller,
            EgressRequest::parse(WebOperation::Fetch, &fixture.url())
                .unwrap()
                .with_response_limit(64),
        )
        .expect("authorized");
    let control = StreamControl::default();
    let response = authorized
        .get_stream(ProxySettings::Direct, None, &control)
        .expect("stream");
    drop(response);
    assert_eq!(
        grant_state(&broker),
        (2, 64, Some(1024 - 64)),
        "an opened, unread response is charged its reserved ceiling"
    );
    assert_eq!(
        fixture.connections(),
        1,
        "only the dispatched request connected"
    );
}

/// A raw relay reports its actual bytes, and an over-budget report settles at
/// the reserved ceiling and returns a budget refusal.
#[test]
fn relay_finish_settles_actual_bytes_and_refuses_an_over_budget_report() {
    let fixture = Fixture::serve("HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nhello", 1);
    let broker = EgressBroker::new(policy(), Arc::new(LookupPool::new(1, 4).unwrap()));
    broker
        .grant(
            loopback_grant("fixture", fixture.port, &[WebOperation::Fetch])
                .requests(4)
                .total_bytes(64),
        )
        .unwrap();
    let caller = session(&broker, &[WebOperation::Fetch]);

    let authorized = broker
        .authorize(
            &caller,
            EgressRequest::parse(WebOperation::Fetch, &fixture.url())
                .unwrap()
                .with_response_limit(8),
        )
        .expect("authorized");
    authorized
        .finish_relay(Some(200), 5, 2)
        .expect("within budget");
    assert_eq!(grant_state(&broker), (1, 5, Some(64 - 5)));

    let authorized = broker
        .authorize(
            &caller,
            EgressRequest::parse(WebOperation::Fetch, &fixture.url())
                .unwrap()
                .with_response_limit(8),
        )
        .expect("authorized");
    let error = authorized
        .finish_relay(Some(200), 100, 0)
        .expect_err("over-budget relay must be refused");
    assert!(matches!(error, EgressError::Transport(_)), "{error:?}");
    assert_eq!(
        grant_state(&broker),
        (2, 5 + 8, Some(64 - 5 - 8)),
        "over-budget relay settles at the reserved ceiling"
    );
    assert_eq!(
        fixture.connections(),
        0,
        "no dispatch was needed to test billing"
    );
}
