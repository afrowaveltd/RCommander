#![cfg(target_os = "linux")]

use native_tls::{Identity, TlsAcceptor};
use openssl::{
    asn1::Asn1Time,
    hash::MessageDigest,
    pkey::{PKey, Private},
    rsa::Rsa,
    x509::{X509, X509Name, extension::*},
};
use rc_network::http::{
    AddressScope, Budget, Client, HttpErrorKind, ProxySettings, Scope, StreamControl, Target,
};
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::time::Duration;

fn certificate(name: &str, key: &PKey<Private>, issuer: Option<(&X509, &PKey<Private>)>) -> X509 {
    let mut distinguished = X509Name::builder().unwrap();
    distinguished.append_entry_by_text("CN", name).unwrap();
    let distinguished = distinguished.build();
    let mut cert = X509::builder().unwrap();
    cert.set_version(2).unwrap();
    let serial = openssl::bn::BigNum::from_u32(if issuer.is_some() { 2 } else { 1 }).unwrap();
    cert.set_serial_number(&serial.to_asn1_integer().unwrap())
        .unwrap();
    cert.set_subject_name(&distinguished).unwrap();
    cert.set_pubkey(key).unwrap();
    cert.set_not_before(&Asn1Time::days_from_now(0).unwrap())
        .unwrap();
    cert.set_not_after(&Asn1Time::days_from_now(2).unwrap())
        .unwrap();
    if let Some((ca, ca_key)) = issuer {
        cert.set_issuer_name(ca.subject_name()).unwrap();
        let alt_name = SubjectAlternativeName::new()
            .dns(name)
            .build(&cert.x509v3_context(Some(ca), None))
            .unwrap();
        cert.append_extension(alt_name).unwrap();
        cert.append_extension(ExtendedKeyUsage::new().server_auth().build().unwrap())
            .unwrap();
        cert.sign(ca_key, MessageDigest::sha256()).unwrap();
    } else {
        cert.set_issuer_name(&distinguished).unwrap();
        cert.append_extension(BasicConstraints::new().critical().ca().build().unwrap())
            .unwrap();
        cert.append_extension(KeyUsage::new().critical().key_cert_sign().build().unwrap())
            .unwrap();
        cert.sign(key, MessageDigest::sha256()).unwrap();
    }
    cert.build()
}

fn read_request(reader: &mut impl BufRead) -> String {
    let mut first = String::new();
    assert_ne!(reader.read_line(&mut first).unwrap(), 0);
    loop {
        let mut header = String::new();
        assert_ne!(reader.read_line(&mut header).unwrap(), 0);
        if header == "\r\n" {
            return first;
        }
    }
}

#[test]
fn connect_verifies_both_ca_and_destination_name() {
    let ca_key = PKey::from_rsa(Rsa::generate(2048).unwrap()).unwrap();
    let leaf_key = PKey::from_rsa(Rsa::generate(2048).unwrap()).unwrap();
    let ca = certificate("RCommander fixture CA", &ca_key, None);
    let leaf = certificate("target.invalid", &leaf_key, Some((&ca, &ca_key)));
    let identity = Identity::from_pkcs8(
        &leaf.to_pem().unwrap(),
        &leaf_key.private_key_to_pem_pkcs8().unwrap(),
    )
    .unwrap();
    let acceptor = TlsAcceptor::new(identity).unwrap();
    for (host, trust, expected) in [
        ("target.invalid", true, true),
        ("other.invalid", true, false),
        ("target.invalid", false, false),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let proxy = listener.local_addr().unwrap();
        let acceptor = acceptor.clone();
        let worker = std::thread::spawn(move || {
            let (socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut reader = BufReader::with_capacity(1, socket);
            assert_eq!(
                read_request(&mut reader),
                format!("CONNECT {host}:443 HTTP/1.1\r\n")
            );
            let mut socket: TcpStream = reader.into_inner();
            socket
                .write_all(b"HTTP/1.1 200 Connection established\r\n\r\n")
                .unwrap();
            let Ok(stream) = acceptor.accept(socket) else {
                assert!(!expected);
                return;
            };
            assert!(expected);
            let mut request = BufReader::new(stream);
            assert_eq!(read_request(&mut request), "GET /tags HTTP/1.1\r\n");
            request
                .get_mut()
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nhello")
                .unwrap();
        });
        let target = Target::parse(&format!("https://{host}")).unwrap();
        let scope = Scope::authorize(target, AddressScope::Configured, |_| true).unwrap();
        let mut client = Client::new(
            scope,
            ProxySettings::manual(&proxy.to_string(), "").unwrap(),
        )
        .with_environment(Default::default());
        if trust {
            client = client.with_root_certificate_der(ca.to_der().unwrap());
        }
        let response = client.get(
            "/tags",
            Budget::new(Duration::from_secs(3)),
            &StreamControl::default(),
        );
        if expected {
            assert_eq!(response.unwrap().body, "hello");
        } else {
            assert_eq!(response.unwrap_err().kind, HttpErrorKind::Tls);
        }
        worker.join().unwrap();
    }
}
