use rc_llm::StreamControl;
use rc_llm::http::{
    AddressScope, Budget, Client, HttpErrorKind, ProxyAuthScheme, ProxySettings, Scope, Target,
};
use std::io::{BufRead, BufReader, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener};
use std::sync::mpsc;
use std::time::Duration;

fn proxy(reply: impl Into<String>) -> (SocketAddr, std::thread::JoinHandle<String>) {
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
        socket.write_all(reply.as_bytes()).unwrap();
        head
    });
    (address, worker)
}

fn routed(origin: &str, proxy: SocketAddr) -> Client {
    let target = Target::parse(origin).unwrap();
    let scope = Scope::authorize(target, AddressScope::Configured, |_| true).unwrap();
    Client::new(
        scope,
        ProxySettings::manual(&format!("http://{proxy}"), "").unwrap(),
    )
    .with_environment(Default::default())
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
fn denied_destination_and_changed_address_have_no_network_effect() {
    let endpoint = TcpListener::bind("127.0.0.1:0").unwrap();
    endpoint.set_nonblocking(true).unwrap();
    let url = format!("http://{}", endpoint.local_addr().unwrap());
    assert_eq!(
        Scope::authorize(Target::parse(&url).unwrap(), AddressScope::Loopback, |_| {
            false
        })
        .unwrap_err()
        .kind,
        HttpErrorKind::Denied
    );
    let pinned = Scope::authorize(
        Target::parse(&url).unwrap(),
        AddressScope::Pinned(vec![Ipv4Addr::new(127, 0, 0, 2).into()]),
        |_| true,
    )
    .unwrap();
    assert_eq!(
        Client::new(pinned, ProxySettings::System)
            .get(
                "/",
                Budget::new(Duration::from_secs(2)),
                &StreamControl::default()
            )
            .unwrap_err()
            .kind,
        HttpErrorKind::Denied
    );
    assert_eq!(
        endpoint.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

#[test]
fn proxy_failure_does_not_resolve_or_dial_the_origin() {
    let reserved = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = reserved.local_addr().unwrap().port();
    drop(reserved);
    let error = routed(
        "http://no-direct-fallback.invalid",
        (Ipv4Addr::LOCALHOST, port).into(),
    )
    .get(
        "/",
        Budget::new(Duration::from_secs(2)),
        &StreamControl::default(),
    )
    .unwrap_err();
    // A direct attempt would yield a DNS error for this reserved name.
    assert_eq!(error.kind, HttpErrorKind::ProxyConnection);
}

#[test]
fn loopback_ignores_a_manual_proxy_even_for_ipv4_mapped_ipv6() {
    assert!(
        Target::parse("http://[::ffff:127.0.0.1]")
            .unwrap()
            .is_loopback()
    );
    let unused = TcpListener::bind("127.0.0.1:0").unwrap();
    unused.set_nonblocking(true).unwrap();
    let (model, peer) = proxy("HTTP/1.1 200 OK\r\nContent-Length: 13\r\n\r\n{\"models\":[]}");
    let provider = rc_llm::OllamaProvider::new(format!("http://{model}"))
        .with_proxy(ProxySettings::manual(&unused.local_addr().unwrap().to_string(), "").unwrap())
        .with_timeout(Duration::from_secs(2));
    assert!(rc_llm::Provider::list_models(&provider).unwrap().is_empty());
    assert!(
        peer.join()
            .unwrap()
            .starts_with("GET /api/tags HTTP/1.1\r\n")
    );
    assert_eq!(
        unused.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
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
    control.cancel();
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
