use rc_llm::StreamControl;
use rc_llm::http::{
    AddressScope, Budget, Client, HttpErrorKind, ProxySettings, Scope, Target,
};
use std::io::{BufRead, BufReader, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener};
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
