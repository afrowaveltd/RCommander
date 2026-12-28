//! Research service acceptance tests: authorized retrieval, evidence, cache
//! freshness, revocation, cancellation and the tool interface.
//!
//! Every fixture is local. The egress broker is real, the policy engine is real,
//! the transport is real; only the destination is a socket in this process.

use super::*;
use crate::contracts::{SearchRequest, SearchResponse, SearchResult};
use rc_core::policy::Policy;
use rc_network::dns::LookupPool;
use rc_network::egress::{CallerScope, EgressGrant, OriginScope, Scheme, Zone};
use rc_network::http::StreamControl;
use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};

/// A page served once per connection.
struct Page {
    port: u16,
    connections: Arc<AtomicUsize>,
    handle: Option<std::thread::JoinHandle<()>>,
    listener: Arc<TcpListener>,
}

impl Page {
    fn serve(body: &'static str, content_type: &'static str, accept: usize) -> Page {
        let listener = Arc::new(TcpListener::bind("127.0.0.1:0").unwrap());
        let port = listener.local_addr().unwrap().port();
        listener.set_nonblocking(true).unwrap();
        let connections = Arc::new(AtomicUsize::new(0));
        let shared = Arc::clone(&listener);
        let counter = Arc::clone(&connections);
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nETag: \"v1\"\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let handle = std::thread::spawn(move || {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            let mut served = 0;
            while served < accept && std::time::Instant::now() < deadline {
                match shared.accept() {
                    Ok((mut socket, _)) => {
                        // Accepted sockets inherit a non-blocking listener's mode on Windows;
                        // without restoring blocking mode, the read below can return WouldBlock
                        // and the handler drops the connection (client sees 10053/10054).
                        socket.set_nonblocking(false).unwrap();
                        counter.fetch_add(1, Ordering::AcqRel);
                        served += 1;
                        socket
                            .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                            .unwrap();
                        // Read the whole request head before answering. A single `read` may return
                        // a prefix of it, and answering then closes the socket while the client is
                        // still sending the rest — which Windows reports as a forcibly closed
                        // connection rather than as the successful exchange the test describes.
                        let mut request = Vec::new();
                        let mut buffer = [0_u8; 1024];
                        while !request.windows(4).any(|window| window == b"\r\n\r\n")
                            && request.len() < 64 * 1024
                        {
                            match socket.read(&mut buffer) {
                                Ok(0) => break,
                                Ok(read) => request.extend_from_slice(&buffer[..read]),
                                Err(_) => break,
                            }
                        }
                        // Drain the request body too. Answering while a POST body is still in
                        // flight can reset the Windows client connection (os error 10054).
                        if let Some(offset) = request.windows(4).position(|w| w == b"\r\n\r\n") {
                            let head_end = offset + 4;
                            let head = String::from_utf8_lossy(&request[..offset]);
                            let content_length = head
                                .lines()
                                .find_map(|line| {
                                    let (name, value) = line.split_once(':')?;
                                    name.eq_ignore_ascii_case("content-length")
                                        .then(|| value.trim().parse::<usize>().ok())
                                        .flatten()
                                })
                                .unwrap_or(0)
                                .min(1024 * 1024);
                            let mut remaining =
                                content_length.saturating_sub(request.len() - head_end);
                            while remaining > 0 {
                                let want = remaining.min(buffer.len());
                                match socket.read(&mut buffer[..want]) {
                                    Ok(0) | Err(_) => break,
                                    Ok(read) => remaining -= read,
                                }
                            }
                        }
                        let _ = socket.write_all(response.as_bytes());
                        let _ = socket.flush();
                    }
                    Err(_) => std::thread::sleep(std::time::Duration::from_millis(5)),
                }
            }
        });
        Page {
            port,
            connections,
            handle: Some(handle),
            listener,
        }
    }

    fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.port)
    }

    fn connections(&self) -> usize {
        self.connections.load(Ordering::Acquire)
    }

    fn assert_no_connection(&self) {
        self.listener.set_nonblocking(true).unwrap();
        assert!(
            self.listener.accept().is_err(),
            "an unauthorized request reached the fixture"
        );
    }
}

impl Drop for Page {
    fn drop(&mut self) {
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn clock(start: i64) -> (Arc<AtomicI64>, Clock) {
    let value = Arc::new(AtomicI64::new(start));
    let shared = Arc::clone(&value);
    (value, Arc::new(move || shared.load(Ordering::Acquire)))
}

/// Build a service over a dedicated broker with a grant for the page fixture.
fn service_for(
    port: u16,
    now: &Arc<AtomicI64>,
    limits: ResearchLimits,
    operations: &[WebOperation],
) -> (ResearchService, Arc<EgressBroker>) {
    let broker = Arc::new(EgressBroker::new(
        Arc::new(Policy::for_user_profile(None)),
        Arc::new(LookupPool::new(1, 8).unwrap()),
    ));
    broker
        .grant(
            EgressGrant::new("research", "read a local fixture", operations)
                .origin(OriginScope::new(Scheme::Http, "127.0.0.1", port, "").unwrap())
                .zones(&[Zone::Loopback])
                .requests(64),
        )
        .unwrap();
    let session = broker.admit(CallerScope::new("agent:test").allowing(operations));
    let clock: Clock = {
        let shared = Arc::clone(now);
        Arc::new(move || shared.load(Ordering::Acquire))
    };
    let service = ResearchService::new(Arc::clone(&broker), session, ProxySettings::Direct, limits)
        .unwrap()
        .with_clock(clock);
    (service, broker)
}

fn fixture(page: &Page, now: &Arc<AtomicI64>) -> (ResearchService, Arc<EgressBroker>) {
    service_for(
        page.port,
        now,
        ResearchLimits::default(),
        &[WebOperation::Fetch],
    )
}

const PAGE: &str = "<html><head><title>Rust release notes</title>\
    <meta property=\"article:published_time\" content=\"2024-08-01\">\
    <a rel=\"license\" href=\"https://creativecommons.org/licenses/by/4.0/\">CC BY</a></head>\
    <body><h1 id=\"intro\">Introduction</h1><p>Rust keeps its promises.</p>\
    <script>alert(1)</script><h2>Details</h2><p>Second paragraph about borrowing.</p>\
    <a href=\"/more\">More</a></body></html>";

#[test]
fn a_retrieval_records_reproducible_evidence() {
    let page = Page::serve(PAGE, "text/html; charset=utf-8", 1);
    let (now, _) = clock(1_700_000_000);
    let (service, _) = fixture(&page, &now);
    let document = service
        .fetch(&page.url("/docs/page"), &StreamControl::default())
        .expect("retrieved");
    let source = &document.source;
    assert_eq!(source.requested_url, page.url("/docs/page"));
    assert_eq!(source.final_url, page.url("/docs/page"));
    assert_eq!(source.status, 200);
    assert_eq!(source.title.as_deref(), Some("Rust release notes"));
    assert_eq!(source.published.as_deref(), Some("2024-08-01"));
    assert_eq!(source.revision.as_deref(), Some("\"v1\""));
    assert_eq!(source.content_hash.len(), 64);
    assert_eq!(
        source.license.as_deref(),
        Some("https://creativecommons.org/licenses/by/4.0/")
    );
    assert_eq!(source.bytes, PAGE.len() as u64);
    assert_eq!(source.grant, "research");
    assert!(matches!(source.cache, CacheState::Retrieved { .. }));
    assert_eq!(document.format, DocumentFormat::Html);
    assert!(
        document.text.contains("Rust keeps its promises."),
        "{}",
        document.text
    );
    assert!(!document.text.contains("alert(1)"));
    assert!(source.anchors.iter().any(|anchor| anchor.id == "intro"));
    assert!(
        source
            .limitations
            .iter()
            .any(|note| note.contains("script"))
    );
}

#[test]
fn a_cancelled_fetch_never_starts_dns_or_reserves_a_request() {
    let calls = Arc::new(AtomicUsize::new(0));
    let resolver = LookupPool::scripted(1, 4, {
        let calls = calls.clone();
        move |_, port| {
            calls.fetch_add(1, Ordering::AcqRel);
            Ok(vec![SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port)])
        }
    })
    .unwrap();
    let broker = Arc::new(EgressBroker::new(
        Arc::new(Policy::for_user_profile(None)),
        Arc::new(resolver),
    ));
    let url = "http://fixture.test/page";
    broker
        .grant(
            EgressGrant::new("fixture", "fixture", &[WebOperation::Fetch])
                .origin_url(url)
                .zones(&[Zone::Loopback]),
        )
        .unwrap();
    let caller = broker.admit(CallerScope::new("agent:test").allowing(&[WebOperation::Fetch]));
    let service = ResearchService::new(
        broker.clone(),
        caller,
        ProxySettings::Direct,
        ResearchLimits::default(),
    )
    .unwrap();
    let control = StreamControl::default();
    control.cancel();

    assert_eq!(
        service.fetch(url, &control).unwrap_err(),
        ResearchError::Cancelled
    );
    assert_eq!(
        calls.load(Ordering::Acquire),
        0,
        "cancelled work started DNS"
    );
    assert_eq!(broker.grants()[0].requests, 0);
}

#[test]
fn retrieval_settles_once_with_or_without_a_fixed_environment() {
    for fixed in [false, true] {
        let page = Page::serve("hello", "text/plain", 1);
        let logs = tempfile::tempdir().unwrap();
        let broker = Arc::new(
            EgressBroker::new(
                Arc::new(Policy::for_user_profile(None)),
                Arc::new(LookupPool::new(1, 4).unwrap()),
            )
            .with_audit(rc_core::audit::AuditLog::new(
                logs.path().join("audit.jsonl"),
                true,
            )),
        );
        let url = page.url("/page");
        broker
            .grant(
                EgressGrant::new("fixture", "fixture", &[WebOperation::Fetch])
                    .origin_url(&url)
                    .zones(&[Zone::Loopback]),
            )
            .unwrap();
        let caller = broker.admit(CallerScope::new("agent:test").allowing(&[WebOperation::Fetch]));
        let mut service = ResearchService::new(
            broker.clone(),
            caller,
            ProxySettings::Environment,
            ResearchLimits::default(),
        )
        .unwrap();
        if fixed {
            service = service.with_environment(Environment::new(
                Some("proxy.test:8080".into()),
                None,
                String::new(),
            ));
        }
        let response = service.fetch(&url, &StreamControl::default()).unwrap();
        assert_eq!(response.body_bytes, 5);
        assert_eq!(broker.grants()[0].requests, 1);
        assert_eq!(
            broker.grants()[0].bytes_used,
            5,
            "fixed environment={fixed}"
        );
        let evidence = broker.evidence();
        assert_eq!(
            evidence
                .iter()
                .filter(|event| event.verdict == rc_core::audit::Verdict::Approved)
                .count(),
            1
        );
        assert_eq!(page.connections(), 1);
    }
}

#[test]
fn a_denied_retrieval_performs_no_network_activity() {
    let page = Page::serve(
        "HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nhi",
        "text/plain",
        1,
    );
    let (now, _) = clock(1_700_000_000);
    // A broker with no grant for this destination at all.
    let broker = Arc::new(EgressBroker::new(
        Arc::new(Policy::for_user_profile(None)),
        Arc::new(LookupPool::new(1, 8).unwrap()),
    ));
    let session = broker.admit(CallerScope::new("agent:test").allowing(&[WebOperation::Fetch]));
    let service = ResearchService::new(
        broker,
        session,
        ProxySettings::Direct,
        ResearchLimits::default(),
    )
    .unwrap()
    .with_clock({
        let shared = Arc::clone(&now);
        Arc::new(move || shared.load(Ordering::Acquire))
    });
    let error = service
        .fetch(&page.url("/x"), &StreamControl::default())
        .expect_err("refused");
    assert_eq!(error.code(), "egress.deny.no_grant");
    assert!(error.remedy().is_some());
    assert_eq!(page.connections(), 0);
    page.assert_no_connection();
}

#[test]
fn a_fresh_cache_serves_a_second_call_and_a_refresh_does_not() {
    let page = Page::serve(PAGE, "text/html", 2);
    let (now, _) = clock(1_000);
    let (service, _) = fixture(&page, &now);
    let first = service
        .excerpt(&page.url("/p"), &[], &StreamControl::default())
        .expect("fetched");
    assert!(matches!(first.source.cache, CacheState::Retrieved { .. }));
    assert_eq!(page.connections(), 1);

    // A second call inside the freshness window is served from the cache.
    now.fetch_add(10, Ordering::AcqRel);
    let second = service
        .excerpt(&page.url("/p"), &[], &StreamControl::default())
        .expect("cached");
    assert!(matches!(
        second.source.cache,
        CacheState::Fresh {
            age_seconds: 10,
            ..
        }
    ));
    assert_eq!(page.connections(), 1, "the cache must not re-fetch");

    // A forced refresh still retrieves.
    service
        .fetch(&page.url("/p"), &StreamControl::default())
        .expect("refreshed");
    assert_eq!(page.connections(), 2);
}

#[test]
fn a_stale_record_is_labelled_and_a_revoked_grant_discards_it() {
    let page = Page::serve(PAGE, "text/html", 2);
    let (now, _) = clock(1_000);
    let (service, broker) = service_for(
        page.port,
        &now,
        ResearchLimits::default(),
        &[WebOperation::Fetch],
    );
    let service = service.with_cache(4, 60);

    service
        .fetch(&page.url("/p"), &StreamControl::default())
        .expect("first retrieval");
    // Past the freshness window: still served, but labelled stale.
    now.fetch_add(120, Ordering::AcqRel);
    let excerpt = service
        .excerpt(&page.url("/p"), &[], &StreamControl::default())
        .expect("stale");
    assert!(
        matches!(
            excerpt.source.cache,
            CacheState::Stale {
                age_seconds: 120,
                ..
            }
        ),
        "{:?}",
        excerpt.source.cache
    );

    // Revoking the grant makes the cached record unusable, so the next call is
    // refused instead of silently serving it.
    assert!(broker.revoke("research"));
    let error = service
        .excerpt(&page.url("/p"), &[], &StreamControl::default())
        .expect_err("revoked");
    assert!(error.code().starts_with("egress.deny"), "{}", error.code());
    assert_eq!(service.cached(), 0, "the record was discarded");
}

#[test]
fn a_narrowed_grant_cannot_authorize_an_old_cached_document() {
    let page = Page::serve(PAGE, "text/html", 1);
    let (now, _) = clock(1_000);
    let (service, broker) = fixture(&page, &now);
    let url = page.url("/outside/page");
    let control = StreamControl::default();
    service.fetch(&url, &control).unwrap();

    broker
        .replace_grant(
            EgressGrant::new("research", "narrowed fixture", &[WebOperation::Fetch])
                .origin_url(&page.url("/inside"))
                .zones(&[Zone::Loopback]),
        )
        .unwrap();
    assert_eq!(
        service.links(&url, &control).unwrap_err().code(),
        "egress.deny.origin"
    );
    assert_eq!(service.cached(), 0);
    assert_eq!(broker.grants()[0].requests, 1);
    page.assert_no_connection();
}

#[test]
fn replacing_a_grant_requires_a_new_retrieval_even_when_the_path_still_matches() {
    let page = Page::serve(PAGE, "text/html", 2);
    let (now, _) = clock(1_000);
    let (service, broker) = fixture(&page, &now);
    let url = page.url("/page");
    let control = StreamControl::default();
    service.fetch(&url, &control).unwrap();

    broker
        .replace_grant(
            EgressGrant::new("research", "new fixture revision", &[WebOperation::Fetch])
                .origin_url(&url)
                .zones(&[Zone::Loopback]),
        )
        .unwrap();
    let excerpt = service.excerpt(&url, &[], &control).unwrap();
    assert!(matches!(excerpt.source.cache, CacheState::Retrieved { .. }));
    assert_eq!(broker.grants()[0].requests, 2);
    assert_eq!(page.connections(), 2);
}

#[test]
fn ending_a_caller_session_withdraws_its_cached_documents() {
    let page = Page::serve(PAGE, "text/html", 1);
    let (now, _) = clock(1_000);
    let (service, broker) = fixture(&page, &now);
    let url = page.url("/page");
    let control = StreamControl::default();
    service.fetch(&url, &control).unwrap();

    assert!(broker.end_session(&service.session));
    assert_eq!(
        service.excerpt(&url, &[], &control).unwrap_err().code(),
        "egress.deny.unknown_caller"
    );
    assert_eq!(service.cached(), 0);
    assert_eq!(broker.grants()[0].requests, 1);
    page.assert_no_connection();
}

#[test]
fn cached_documents_are_rechecked_against_current_policy() {
    use rc_core::policy::{Grant, Operation};

    let page = Page::serve(PAGE, "text/html", 1);
    let (time, broker_clock) = clock(100);
    let mut policy = Policy::restrictive();
    policy.grant(
        Grant::new("short", "network for one second", &[Operation::Network])
            .root("web.fetch")
            .until(101),
    );
    let broker = Arc::new(
        EgressBroker::new(Arc::new(policy), Arc::new(LookupPool::new(1, 4).unwrap()))
            .with_clock(broker_clock),
    );
    let url = page.url("/page");
    broker
        .grant(
            EgressGrant::new("fixture", "fixture", &[WebOperation::Fetch])
                .origin_url(&url)
                .zones(&[Zone::Loopback]),
        )
        .unwrap();
    let session = broker.admit(CallerScope::new("agent:test").allowing(&[WebOperation::Fetch]));
    let service = ResearchService::new(
        broker.clone(),
        session,
        ProxySettings::Direct,
        ResearchLimits::default(),
    )
    .unwrap();
    let control = StreamControl::default();
    service.fetch(&url, &control).unwrap();

    time.store(101, Ordering::Release);
    assert_eq!(
        service.excerpt(&url, &[], &control).unwrap_err().code(),
        "agent.deny.expired"
    );
    assert_eq!(service.cached(), 0);
    assert_eq!(broker.grants()[0].requests, 1);
    page.assert_no_connection();
}

#[test]
fn an_excerpt_is_bounded_and_centres_on_a_term() {
    let long = format!(
        "<html><body><p>{}{}{}</p></body></html>",
        "a".repeat(2000),
        "NEEDLE",
        "b".repeat(2000)
    );
    let page = Page::serve(Box::leak(long.into_boxed_str()), "text/html", 1);
    let (now, _) = clock(1_000);
    let limits = ResearchLimits {
        excerpt_chars: 200,
        ..ResearchLimits::default()
    };
    let (service, _) = service_for(page.port, &now, limits, &[WebOperation::Fetch]);

    let plain = service
        .excerpt(&page.url("/p"), &[], &StreamControl::default())
        .expect("excerpt");
    assert_eq!(plain.text.chars().count(), 200);
    assert!(plain.truncated);
    assert!(!plain.text.contains("NEEDLE"), "the start was expected");

    // With a term the window moves to the passage that contains it. The cache
    // serves the same document, so the fixture sees one connection only.
    let centred = service
        .excerpt(
            &page.url("/p"),
            &["needle".to_string()],
            &StreamControl::default(),
        )
        .expect("centred excerpt");
    assert_eq!(centred.text.chars().count(), 200);
    assert!(centred.text.contains("NEEDLE"), "{}", centred.text);
    assert!(centred.truncated);
    assert_eq!(page.connections(), 1);
}

#[test]
fn query_publication_and_snippets_are_distinguished() {
    struct Fake {
        endpoint: rc_network::egress::LogicalDestination,
        calls: Arc<AtomicUsize>,
    }
    impl SearchProvider for Fake {
        fn name(&self) -> &str {
            "fake"
        }
        fn prepare(&self, request: &SearchRequest) -> Result<crate::SearchExchange, ResearchError> {
            Ok(crate::SearchExchange {
                destination: self.endpoint.clone(),
                json_body: Some(json!({ "query": request.query })),
            })
        }
        fn decode(
            &self,
            request: &SearchRequest,
            response: &rc_network::http::Response,
        ) -> Result<SearchResponse, ResearchError> {
            assert_eq!(response.body, "decoded only after retrieval");
            self.calls.fetch_add(1, Ordering::AcqRel);
            let mut snippet =
                SearchResult::new("A result", "https://example.test/a", "a snippet", 99);
            snippet.snippet_is_retrieved = true;
            Ok(SearchResponse {
                provider: "untrusted response label".into(),
                query: request.query.clone(),
                results: vec![snippet],
                retrieved_at: 1_000,
                total_estimate: Some(1),
                limitations: Vec::new(),
            })
        }
    }

    let page = Page::serve("decoded only after retrieval", "text/plain", 1);
    let url = page.url("/search");
    let calls = Arc::new(AtomicUsize::new(0));
    let provider = Arc::new(Fake {
        calls: calls.clone(),
        endpoint: rc_network::egress::LogicalDestination::parse(&url).unwrap(),
    });
    let connect = |publish, grant| {
        let mut policy = Policy::for_user_profile(None);
        if publish {
            policy.approve_for_session(rc_core::policy::Operation::Publish);
        }
        let broker = Arc::new(EgressBroker::new(
            Arc::new(policy),
            Arc::new(LookupPool::new(1, 4).unwrap()),
        ));
        if grant {
            broker
                .grant(
                    EgressGrant::new("search", "fixture", &[WebOperation::Search])
                        .origin_url(&url)
                        .zones(&[Zone::Loopback]),
                )
                .unwrap();
        }
        let session =
            broker.admit(CallerScope::new("agent:test").allowing(&[WebOperation::Search]));
        let service = ResearchService::new(
            broker.clone(),
            session,
            ProxySettings::Direct,
            ResearchLimits::default(),
        )
        .unwrap()
        .with_provider(provider.clone())
        .with_clock(Arc::new(|| 2_000));
        (service, broker)
    };
    let control = StreamControl::default();
    let request = SearchRequest::new("rust unions", 5);

    let (service, _) = connect(false, true);
    assert_eq!(
        service.search(&request, &control).unwrap_err().code(),
        "egress.deny.approval_required"
    );
    let (service, _) = connect(true, false);
    assert_eq!(
        service.search(&request, &control).unwrap_err().code(),
        "egress.deny.no_grant"
    );
    assert_eq!(calls.load(Ordering::Acquire), 0);
    page.assert_no_connection();

    let (service, broker) = connect(true, true);
    let response = service.search(&request, &control).expect("search");
    assert_eq!(response.provider, "fake");
    assert_eq!(response.query, "rust unions");
    assert_eq!(response.retrieved_at, 2_000);
    assert_eq!(response.results.len(), 1);
    assert!(!response.results[0].snippet_is_retrieved);
    assert_eq!(response.results[0].rank, 1);
    assert!(
        response
            .limitations
            .iter()
            .any(|note| note.contains("snippets"))
    );
    assert_eq!(calls.load(Ordering::Acquire), 1);
    assert_eq!(broker.grants()[0].requests, 1);
    assert_eq!(broker.grants()[0].bytes_used, 28);
    assert_eq!(page.connections(), 1);

    assert!(
        service
            .search(&SearchRequest::new("", 5), &control)
            .is_err()
    );
    assert_eq!(calls.load(Ordering::Acquire), 1);
}

#[test]
fn without_a_provider_a_search_reports_unavailability() {
    let broker = Arc::new(EgressBroker::new(
        Arc::new(Policy::for_user_profile(None)),
        Arc::new(LookupPool::new(1, 4).unwrap()),
    ));
    let session = broker.admit(CallerScope::new("agent:test").allowing(&[WebOperation::Search]));
    let service = ResearchService::new(
        broker,
        session,
        ProxySettings::Direct,
        ResearchLimits::default(),
    )
    .unwrap();
    let error = service
        .search(&SearchRequest::new("x", 1), &StreamControl::default())
        .expect_err("no provider");
    assert_eq!(error.code(), "research.provider");
}

#[test]
fn the_tool_interface_validates_arguments_and_returns_json() {
    let page = Page::serve(PAGE, "text/html", 1);
    let (now, _) = clock(1_000);
    let (service, _) = fixture(&page, &now);
    let fetched = service
        .call_tool("web.fetch", &serde_json::json!({ "url": page.url("/p") }))
        .expect("tool call");
    assert_eq!(fetched["source"]["status"], 200);
    assert_eq!(fetched["format"], "html");
    assert!(fetched["text"].as_str().unwrap().contains("borrowing"));

    let links = service
        .call_tool("web.links", &serde_json::json!({ "url": page.url("/p") }))
        .expect("links");
    let list = links["links"].as_array().expect("an array");
    // The page declares a license link and one in-page link; both are evidence, and
    // neither is followed.
    assert_eq!(list.len(), 2, "{list:?}");
    assert!(list.iter().any(|link| link["url"] == page.url("/more")));
    assert!(list.iter().any(|link| {
        link["rel"] == "license"
            && link["url"]
                .as_str()
                .unwrap()
                .starts_with("https://creativecommons.org/")
    }));

    let excerpt = service
        .call_tool(
            "web.extract",
            &serde_json::json!({ "url": page.url("/p"), "terms": ["borrowing"] }),
        )
        .expect("excerpt");
    assert!(excerpt["text"].as_str().unwrap().contains("borrowing"));

    // Invalid arguments are refused with a message, before any request.
    let error = service
        .call_tool("web.fetch", &serde_json::json!({}))
        .expect_err("no url");
    assert!(error.contains("`url`"), "{error}");
    let error = service
        .call_tool("web.unknown", &serde_json::json!({}))
        .expect_err("unknown tool");
    assert!(error.contains("unknown research tool"), "{error}");
}

#[test]
fn a_cancelled_retrieval_stops_before_the_network() {
    let page = Page::serve(
        "HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nhi",
        "text/plain",
        1,
    );
    let (now, _) = clock(1_000);
    let (service, _) = fixture(&page, &now);
    let control = StreamControl::default();
    control.cancel();
    let error = service
        .fetch(&page.url("/p"), &control)
        .expect_err("cancelled");
    assert_eq!(error.code(), "research.cancelled");
    page.assert_no_connection();
}

#[test]
fn an_invalid_url_is_refused_without_touching_the_network() {
    let page = Page::serve(
        "HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nhi",
        "text/plain",
        1,
    );
    let (now, _) = clock(1_000);
    let (service, _) = fixture(&page, &now);
    for url in [
        "not a url",
        "ftp://example.test/x",
        "http://user:pw@127.0.0.1/",
        "http://127.0.0.1:99999/",
    ] {
        let error = service
            .fetch(url, &StreamControl::default())
            .expect_err("refused");
        assert!(
            error.code().starts_with("research."),
            "{url}: {}",
            error.code()
        );
    }
    page.assert_no_connection();
}

#[test]
fn limits_are_enforced_before_any_request() {
    let broker = Arc::new(EgressBroker::new(
        Arc::new(Policy::for_user_profile(None)),
        Arc::new(LookupPool::new(1, 4).unwrap()),
    ));
    let session = broker.admit(CallerScope::new("agent:test").allowing(&[WebOperation::Fetch]));
    let limits = ResearchLimits {
        max_bytes: 0,
        ..ResearchLimits::default()
    };
    assert_eq!(
        ResearchService::new(broker, session, ProxySettings::Direct, limits).unwrap_err(),
        ResearchError::InvalidLimits
    );
}

#[test]
fn the_links_of_a_document_are_bounded_and_absolute() {
    let mut body = String::from("<body>");
    for index in 0..50 {
        body.push_str(&format!("<a href=\"/p{index}\">link {index}</a>"));
    }
    body.push_str("</body>");
    let page = Page::serve(Box::leak(body.into_boxed_str()), "text/html", 1);
    let (now, _) = clock(1_000);
    let limits = ResearchLimits {
        max_links: 10,
        ..ResearchLimits::default()
    };
    let (service, _) = service_for(page.port, &now, limits, &[WebOperation::Fetch]);
    let (source, links) = service
        .links(&page.url("/p"), &StreamControl::default())
        .expect("links");
    assert_eq!(links.len(), 10);
    assert!(
        links
            .iter()
            .all(|link| link.url.starts_with("http://127.0.0.1:"))
    );
    assert_eq!(source.status, 200);
}

#[test]
fn an_unknown_port_is_not_reported_as_a_port() {
    // Sanity check on the fixture helper: an unused port is really unused.
    let reserved = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = reserved.local_addr().unwrap().port();
    drop(reserved);
    assert!(
        std::net::TcpStream::connect(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port))
            .is_err()
    );
}

#[test]
fn page_fixture_handles_split_request_without_connection_reset() {
    // Regression for the Windows non-blocking accept inheritance: the fixture must wait for
    // the complete request head instead of dropping the accepted socket on a WouldBlock read.
    let page = Page::serve("split-ok", "text/plain", 1);
    let mut stream = TcpStream::connect(("127.0.0.1", page.port)).expect("connect fixture");
    stream
        .set_read_timeout(Some(std::time::Duration::from_secs(5)))
        .unwrap();
    stream
        .write_all(b"GET /split HTTP/1.1\r\nHost: 127.0.0.1\r\n")
        .unwrap();
    stream.flush().unwrap();
    std::thread::sleep(std::time::Duration::from_millis(20));
    stream.write_all(b"\r\n").unwrap();
    stream.flush().unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    assert!(response.contains("200 OK"), "{response}");
    assert!(response.contains("split-ok"), "{response}");
}
