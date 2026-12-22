//! HTTP transport contract fixtures; never consult the runner's real proxy settings.
use super::{
    AddressScope, Budget, Client, HttpErrorKind, ProxySettings, Scope, StreamControl, Target,
};
use crate::http::ProxyAuthScheme;
use std::io::{BufRead, BufReader, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener};
use std::sync::mpsc;
use std::time::Duration;

fn proxy(reply: impl Into<String>) -> (SocketAddr, std::thread::JoinHandle<String>) {
    proxy_with_delay(reply, Duration::ZERO)
}

fn proxy_with_delay(
    reply: impl Into<String>,
    delay: Duration,
) -> (SocketAddr, std::thread::JoinHandle<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let reply = reply.into();
    let worker = std::thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let mut reader = BufReader::new(socket.try_clone().unwrap());
        let mut head = String::new();
        loop {
            let mut line = String::new();
            assert_ne!(reader.read_line(&mut line).unwrap(), 0);
            head.push_str(&line);
            if line == "\r\n" {
                break;
            }
        }
        std::thread::sleep(delay);
        socket.write_all(reply.as_bytes()).unwrap();
        head
    });
    (address, worker)
}

fn routed(origin: &str, proxy: SocketAddr) -> Client {
    scoped_route(origin, proxy, AddressScope::Configured)
}

fn scoped_route(origin: &str, proxy: SocketAddr, addresses: AddressScope) -> Client {
    let target = Target::parse(origin).unwrap();
    let scope = Scope::authorize(target, addresses, |_| true).unwrap();
    Client::new(
        scope,
        ProxySettings::manual(&format!("http://{proxy}"), "").unwrap(),
    )
    .with_environment(Default::default())
    .with_test_system_report(crate::proxy::fixture_no_system_proxy())
}

#[test]
fn an_http_proxy_receives_absolute_form_and_the_approved_host() {
    let (address, peer) = proxy("HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nOK");
    let response = routed("http://origin.invalid:8081/api", address)
        .get(
            "/tags",
            Budget::new(Duration::from_secs(2)),
            &StreamControl::default(),
        )
        .unwrap();
    assert_eq!(response.body, "OK");
    let wire = peer.join().unwrap();
    assert!(
        wire.starts_with("GET http://origin.invalid:8081/api/tags HTTP/1.1\r\n"),
        "{wire:?}"
    );
    assert!(wire.contains("\r\nHost: origin.invalid:8081\r\n"));
}

#[test]
fn a_delayed_proxy_response_still_completes_within_the_request_budget() {
    let (address, peer) = proxy_with_delay(
        "HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nOK",
        Duration::from_millis(100),
    );
    let response = routed("http://origin.invalid", address)
        .get(
            "/",
            Budget::new(Duration::from_secs(2)),
            &StreamControl::default(),
        )
        .unwrap();
    assert_eq!(response.body, "OK");
    let wire = peer.join().unwrap();
    assert!(wire.starts_with("GET http://origin.invalid:80/ HTTP/1.1\r\n"));
}

#[test]
fn a_connect_challenge_is_typed_and_its_token_is_not_logged() {
    let (address, peer) = proxy(
        "HTTP/1.1 407 Proxy Authentication Required\r\nProxy-Authenticate: NTLM private-challenge\r\nContent-Length: 0\r\n\r\n",
    );
    let error = routed("https://target.invalid", address)
        .get(
            "/tags",
            Budget::new(Duration::from_secs(2)),
            &StreamControl::default(),
        )
        .unwrap_err();
    assert!(matches!(
        error.kind,
        HttpErrorKind::ProxyAuthentication { ref schemes } if schemes.as_slice() == [ProxyAuthScheme::Ntlm]
    ));
    assert!(!format!("{error:?}").contains("private-challenge"));
    assert!(
        peer.join()
            .unwrap()
            .starts_with("CONNECT target.invalid:443 HTTP/1.1\r\n")
    );
}

#[test]
fn redirects_never_open_a_connection_to_a_different_destination() {
    let other = TcpListener::bind("127.0.0.1:0").unwrap();
    other.set_nonblocking(true).unwrap();
    let reply = format!(
        "HTTP/1.1 302 Found\r\nLocation: http://{}/private\r\nContent-Length: 0\r\n\r\n",
        other.local_addr().unwrap()
    );
    let (address, peer) = proxy(reply);
    let error = routed("http://origin.invalid", address)
        .get(
            "/tags",
            Budget::new(Duration::from_secs(2)),
            &StreamControl::default(),
        )
        .unwrap_err();
    assert_eq!(error.kind, HttpErrorKind::Redirect);
    assert!(other.accept().is_err());
    peer.join().unwrap();
}

#[test]
fn proxy_failure_does_not_resolve_or_dial_the_origin() {
    use crate::dns::{Lookup, ResolveError, Resolver};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[derive(Default)]
    struct NoOriginLookup(AtomicUsize);

    impl Resolver for NoOriginLookup {
        fn start(&self, _host: String, _port: u16) -> Result<Lookup, ResolveError> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Err(ResolveError::Failed("unexpected DNS lookup".into()))
        }
    }

    let reserved = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = reserved.local_addr().unwrap().port();
    drop(reserved);
    let resolver = Arc::new(NoOriginLookup::default());
    let error = routed(
        "http://no-direct-fallback.invalid",
        (Ipv4Addr::LOCALHOST, port).into(),
    )
    .with_resolver(resolver.clone())
    .get(
        "/",
        Budget::new(Duration::from_secs(2)),
        &StreamControl::default(),
    )
    .unwrap_err();
    // A closed port may be refused immediately or consume the connection deadline.
    // Neither outcome may cause a direct fallback, even if DNS would fail quickly.
    assert!(matches!(
        error.kind,
        HttpErrorKind::ProxyConnection | HttpErrorKind::TimedOut
    ));
    assert_eq!(resolver.0.load(Ordering::SeqCst), 0);
}

#[test]
fn proxy_dns_failure_is_classified_without_resolving_the_origin() {
    use crate::dns::{Lookup, ResolveError, Resolver};
    use std::sync::{Arc, Mutex};

    #[derive(Default)]
    struct RecordingResolver(Mutex<Vec<(String, u16)>>);

    impl Resolver for RecordingResolver {
        fn start(&self, host: String, port: u16) -> Result<Lookup, ResolveError> {
            self.0.lock().unwrap().push((host, port));
            Err(ResolveError::Failed("fixture proxy unavailable".into()))
        }
    }

    let target = Target::parse("http://origin.invalid").unwrap();
    let scope = Scope::authorize(target, AddressScope::Configured, |_| true).unwrap();
    let resolver = Arc::new(RecordingResolver::default());
    let error = Client::new(
        scope,
        ProxySettings::manual("http://proxy.invalid:8080", "").unwrap(),
    )
    .with_environment(Default::default())
    .with_test_system_report(crate::proxy::fixture_no_system_proxy())
    .with_resolver(resolver.clone())
    .get(
        "/",
        Budget::new(Duration::from_secs(2)),
        &StreamControl::default(),
    )
    .unwrap_err();
    assert_eq!(error.kind, HttpErrorKind::ProxyConnection);
    assert_eq!(
        *resolver.0.lock().unwrap(),
        vec![("proxy.invalid".to_string(), 8080)]
    );
}

#[test]
fn oversized_and_malformed_proxy_responses_fail_explicitly() {
    for (reply, expected) in [
        (
            "HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\nABCD",
            HttpErrorKind::Budget,
        ),
        (
            "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nTransfer-Encoding: chunked\r\n\r\n",
            HttpErrorKind::Protocol,
        ),
    ] {
        let (address, peer) = proxy(reply);
        let mut budget = Budget::new(Duration::from_secs(2));
        budget.response_bytes = 3;
        let error = routed("http://origin.invalid", address)
            .get("/", budget, &StreamControl::default())
            .unwrap_err();
        assert_eq!(error.kind, expected);
        peer.join().unwrap();
    }
}

#[test]
fn cancellation_closes_an_inflight_proxy_exchange() {
    assert_cancellation_closes_proxy_exchange(true);
}

#[cfg(windows)]
#[test]
fn cancellation_does_not_depend_on_interrupting_a_blocking_windows_socket() {
    // Exercise the fallback independently of shutdown on a duplicated socket.
    assert_cancellation_closes_proxy_exchange(false);
}

fn assert_cancellation_closes_proxy_exchange(shutdown_socket: bool) {
    use std::io::Read as _;
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let (arrived, wait) = mpsc::channel();
    let proxy = std::thread::spawn(move || {
        let (socket, _) = listener.accept().unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let mut input = BufReader::new(socket);
        loop {
            let mut line = String::new();
            assert_ne!(input.read_line(&mut line).unwrap(), 0);
            if line == "\r\n" {
                break;
            }
        }
        arrived.send(()).unwrap();
        assert_eq!(input.read(&mut [0]).unwrap(), 0);
    });
    let control = StreamControl::default();
    let running = control.clone();
    let worker = std::thread::spawn(move || {
        routed("http://origin.invalid", address).get(
            "/",
            Budget::new(Duration::from_secs(5)),
            &running,
        )
    });
    wait.recv_timeout(Duration::from_secs(3)).unwrap();
    if shutdown_socket {
        control.cancel();
    } else {
        control
            .cancelled
            .store(true, std::sync::atomic::Ordering::Release);
    }
    assert_eq!(
        worker.join().unwrap().unwrap_err().kind,
        HttpErrorKind::Cancelled
    );
    proxy.join().unwrap();
}

#[test]
fn connect_success_still_requires_a_verified_tls_handshake() {
    use std::io::Read as _;
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let proxy = std::thread::spawn(move || {
        let (socket, _) = listener.accept().unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let mut input = BufReader::new(socket);
        let mut line = String::new();
        input.read_line(&mut line).unwrap();
        assert_eq!(line, "CONNECT target.invalid:443 HTTP/1.1\r\n");
        loop {
            line.clear();
            assert_ne!(input.read_line(&mut line).unwrap(), 0);
            if line == "\r\n" {
                break;
            }
        }
        input
            .get_mut()
            .write_all(b"HTTP/1.1 200 Connection established\r\n\r\n")
            .unwrap();
        let mut first = [0];
        input.read_exact(&mut first).unwrap();
        assert_eq!(first[0], 0x16);
        input.get_mut().write_all(b"unsafe cleartext\r\n").unwrap();
    });
    let error = routed("https://target.invalid", address)
        .get(
            "/",
            Budget::new(Duration::from_secs(2)),
            &StreamControl::default(),
        )
        .unwrap_err();
    assert_eq!(error.kind, HttpErrorKind::Tls);
    proxy.join().unwrap();
}

#[test]
fn local_model_request_reaches_only_loopback_despite_system_proxy() {
    let unused_proxy = TcpListener::bind("127.0.0.1:0").unwrap();
    unused_proxy.set_nonblocking(true).unwrap();
    let (model, peer) = proxy("HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nOK");
    let mut report = crate::proxy::fixture_no_system_proxy();
    let settings =
        ProxySettings::manual(&unused_proxy.local_addr().unwrap().to_string(), "").unwrap();
    let ProxySettings::Manual { endpoint, .. } = &settings else {
        panic!("expected manual proxy");
    };
    report.http = Some(endpoint.clone());
    report.https = Some(endpoint.clone());
    report.auto = crate::proxy::AutoProxy::WpadEnabled;
    // Even unsupported system bypass syntax is irrelevant to a local request.
    report.bypass = "192.0.2.0/24".into();

    let target = Target::parse(&format!("http://{model}")).unwrap();
    let scope = Scope::authorize(target, AddressScope::Loopback, |_| true).unwrap();
    let response = Client::new(scope, ProxySettings::System)
        .with_environment(crate::proxy::Environment::new(
            Some("invalid proxy".into()),
            None,
            "invalid bypass".into(),
        ))
        .with_test_system_report(report)
        .get(
            "/api/tags",
            Budget::new(Duration::from_secs(2)),
            &StreamControl::default(),
        )
        .unwrap();
    assert_eq!(response.body, "OK");
    assert!(
        peer.join()
            .unwrap()
            .starts_with("GET /api/tags HTTP/1.1\r\n")
    );
    assert_eq!(
        unused_proxy.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

#[test]
fn automatic_proxy_policy_blocks_manual_route_before_any_socket_effect() {
    let peer = TcpListener::bind("127.0.0.1:0").unwrap();
    peer.set_nonblocking(true).unwrap();
    for auto in [
        crate::proxy::AutoProxy::PacConfigured,
        crate::proxy::AutoProxy::WpadEnabled,
    ] {
        let mut report = crate::proxy::fixture_no_system_proxy();
        report.auto = auto;
        let error = routed("https://target.invalid", peer.local_addr().unwrap())
            .with_test_system_report(report)
            .get(
                "/",
                Budget::new(Duration::from_secs(2)),
                &StreamControl::default(),
            )
            .unwrap_err();
        assert_eq!(
            error.kind,
            HttpErrorKind::ProxyConfiguration(crate::proxy::ProxyError::SystemAutoProxyUnsupported)
        );
        assert_eq!(
            peer.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    }
}

#[test]
fn pinned_https_tunnels_only_to_an_approved_address() {
    for ip in ["192.0.2.17", "2001:db8::17"] {
        let (address, peer) = proxy("HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n");
        let pin = ip.parse().unwrap();
        let client = scoped_route(
            "https://provider.invalid:8443",
            address,
            AddressScope::Pinned(vec![pin]),
        );
        let error = client
            .get(
                "/private",
                Budget::new(Duration::from_secs(2)),
                &StreamControl::default(),
            )
            .unwrap_err();
        assert_eq!(error.kind, HttpErrorKind::ProxyConnection);
        let authority = SocketAddr::new(pin, 8443);
        assert_eq!(
            peer.join().unwrap(),
            format!("CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\n\r\n")
        );
    }
}

#[test]
fn invalid_pins_fail_before_dialing_the_proxy() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = listener.local_addr().unwrap();
    let pin = Ipv4Addr::new(192, 0, 2, 17).into();
    for (origin, pins) in [
        ("https://provider.invalid", vec![]),
        ("https://192.0.2.18", vec![pin]),
        ("http://provider.invalid", vec![pin]),
    ] {
        let error = scoped_route(origin, address, AddressScope::Pinned(pins))
            .get(
                "/",
                Budget::new(Duration::from_secs(2)),
                &StreamControl::default(),
            )
            .unwrap_err();
        assert_eq!(error.kind, HttpErrorKind::Denied);
    }
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}
