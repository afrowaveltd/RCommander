//! Download acceptance tests: a real socket, a real directory, real bytes.
//!
//! Each fixture is a bounded local server; nothing here reaches an external
//! service, and every directory is a temporary directory that is removed with the
//! test.

use super::*;
use crate::contracts::ResearchLimits;
use crate::service::ResearchService;
use rc_core::policy::Policy;
use rc_network::dns::LookupPool;
use rc_network::egress::{CallerScope, EgressBroker, EgressGrant, OriginScope, Scheme, Zone};
use rc_network::http::{ProxySettings, StreamControl};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

/// A server that answers every connection with the same raw body.
struct Server {
    port: u16,
    connections: Arc<AtomicUsize>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl Server {
    fn serve(body: &'static [u8], content_type: &'static str, accept: usize) -> Server {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        listener.set_nonblocking(true).unwrap();
        let connections = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&connections);
        let handle = std::thread::spawn(move || {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            let mut served = 0;
            while served < accept && std::time::Instant::now() < deadline {
                match listener.accept() {
                    Ok((mut socket, _)) => {
                        counter.fetch_add(1, Ordering::AcqRel);
                        served += 1;
                        socket
                            .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                            .unwrap();
                        let mut buffer = [0_u8; 4096];
                        let _ = socket.read(&mut buffer);
                        let head = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nETag: \"v1\"\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        );
                        let _ = socket.write_all(head.as_bytes());
                        let _ = socket.write_all(body);
                    }
                    Err(_) => std::thread::sleep(std::time::Duration::from_millis(5)),
                }
            }
        });
        Server {
            port,
            connections,
            handle: Some(handle),
        }
    }

    fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.port)
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn service(port: u16) -> Arc<ResearchService> {
    let broker = Arc::new(EgressBroker::new(
        Arc::new(Policy::for_user_profile(None)),
        Arc::new(LookupPool::new(1, 8).unwrap()),
    ));
    broker
        .grant(
            EgressGrant::new(
                "artifacts",
                "download an authorized artifact",
                &[WebOperation::Download],
            )
            .origin(OriginScope::new(Scheme::Http, "127.0.0.1", port, "").unwrap())
            .zones(&[Zone::Loopback])
            .requests(16),
        )
        .unwrap();
    let session = broker.admit(CallerScope::new("agent:test").allowing(&[WebOperation::Download]));
    Arc::new(
        ResearchService::new(
            broker,
            session,
            ProxySettings::Direct,
            ResearchLimits::default(),
        )
        .unwrap(),
    )
}

const BODY: &[u8] = b"artifact bytes for the download test";

#[test]
fn an_artifact_is_streamed_verified_and_placed() {
    let server = Server::serve(BODY, "application/octet-stream", 1);
    let directory = tempfile::tempdir().unwrap();
    let service = service(server.port);
    let spec = DownloadSpec::new(server.url("/files/release.bin"), directory.path());
    let artifact = service
        .download(&spec, &StreamControl::default())
        .expect("downloaded");
    assert_eq!(artifact.path, directory.path().join("release.bin"));
    assert_eq!(std::fs::read(&artifact.path).unwrap(), BODY);
    assert_eq!(artifact.bytes, BODY.len() as u64);
    assert_eq!(
        artifact.content_type.as_deref(),
        Some("application/octet-stream")
    );
    assert_eq!(artifact.source.status, 200);
    assert_eq!(artifact.source.revision.as_deref(), Some("\"v1\""));
    assert_eq!(artifact.source.content_hash, artifact.sha256);
    assert_eq!(artifact.sha256.len(), 64);
    assert!(artifact.checksum_matches.is_none());
    assert!(!artifact.renamed);
    assert!(
        artifact
            .limitations
            .iter()
            .any(|note| note.contains("not inspected"))
    );
    // No partial file is left behind.
    let leftovers: Vec<_> = std::fs::read_dir(directory.path())
        .unwrap()
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.file_name().to_string_lossy().contains("partial"))
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
}

#[test]
fn a_matching_checksum_is_recorded_and_a_mismatch_places_nothing() {
    let server = Server::serve(BODY, "application/octet-stream", 2);
    let directory = tempfile::tempdir().unwrap();
    let service = service(server.port);
    let good = format!("{:x}", Sha256::digest(BODY));
    let spec = DownloadSpec::new(server.url("/f.bin"), directory.path()).with_checksum(&good);
    let artifact = service
        .download(&spec, &StreamControl::default())
        .expect("downloaded");
    assert_eq!(artifact.checksum_matches, Some(true));
    assert_eq!(artifact.sha256, good);

    let other = tempfile::tempdir().unwrap();
    let spec = DownloadSpec::new(server.url("/g.bin"), other.path()).with_checksum("0".repeat(64));
    let error = service
        .download(&spec, &StreamControl::default())
        .expect_err("mismatch");
    assert_eq!(error.code(), "download.checksum_mismatch");
    // Nothing was placed and nothing was left behind.
    assert_eq!(std::fs::read_dir(other.path()).unwrap().count(), 0);
}

#[test]
fn an_existing_file_is_refused_unless_replacement_was_asked_for() {
    let server = Server::serve(BODY, "application/octet-stream", 2);
    let directory = tempfile::tempdir().unwrap();
    let service = service(server.port);
    let existing = directory.path().join("release.bin");
    std::fs::write(&existing, b"original").unwrap();

    let spec = DownloadSpec::new(server.url("/release.bin"), directory.path());
    let error = service
        .download(&spec, &StreamControl::default())
        .expect_err("refused");
    assert_eq!(error.code(), "download.exists");
    assert_eq!(std::fs::read(&existing).unwrap(), b"original");

    // With an explicit replacement the file is replaced only by the new bytes.
    let spec = DownloadSpec::new(server.url("/release.bin"), directory.path())
        .with_overwrite(Overwrite::Replace);
    let artifact = service
        .download(&spec, &StreamControl::default())
        .expect("replaced");
    assert_eq!(std::fs::read(&artifact.path).unwrap(), BODY);
}

#[test]
fn a_collision_can_be_renamed_instead_of_replaced() {
    let server = Server::serve(BODY, "application/octet-stream", 1);
    let directory = tempfile::tempdir().unwrap();
    let service = service(server.port);
    std::fs::write(directory.path().join("release.bin"), b"original").unwrap();
    let spec = DownloadSpec::new(server.url("/release.bin"), directory.path())
        .with_overwrite(Overwrite::Rename);
    let artifact = service
        .download(&spec, &StreamControl::default())
        .expect("renamed");
    assert_eq!(artifact.path, directory.path().join("release-1.bin"));
    assert!(artifact.renamed);
    assert_eq!(
        std::fs::read(directory.path().join("release.bin")).unwrap(),
        b"original"
    );
}

#[test]
fn the_server_cannot_choose_a_path() {
    let server = Server::serve(BODY, "application/octet-stream", 1);
    let directory = tempfile::tempdir().unwrap();
    let outside = directory.path().parent().unwrap().to_path_buf();
    let service = service(server.port);
    let spec = DownloadSpec::new(server.url("/x"), directory.path()).with_name("../escape.bin");
    let artifact = service
        .download(&spec, &StreamControl::default())
        .expect("downloaded under a safe name");
    assert!(artifact.path.starts_with(directory.path()));
    assert!(!outside.join("escape.bin").exists());
    assert_eq!(artifact.path.file_name().unwrap(), "escape.bin");
}

#[test]
fn a_destination_that_is_not_a_directory_is_refused() {
    let server = Server::serve(BODY, "application/octet-stream", 1);
    let directory = tempfile::tempdir().unwrap();
    let file = directory.path().join("not-a-dir");
    std::fs::write(&file, b"x").unwrap();
    let service = service(server.port);
    let spec = DownloadSpec::new(server.url("/f.bin"), &file);
    let error = service
        .download(&spec, &StreamControl::default())
        .expect_err("refused");
    assert_eq!(error.code(), "download.destination");
    assert_eq!(server.connections.load(Ordering::Acquire), 0);
}

#[test]
fn a_cancelled_download_leaves_no_partial_file() {
    let server = Server::serve(BODY, "application/octet-stream", 1);
    let directory = tempfile::tempdir().unwrap();
    let service = service(server.port);
    let control = StreamControl::default();
    control.cancel();
    let spec = DownloadSpec::new(server.url("/f.bin"), directory.path());
    let error = service.download(&spec, &control).expect_err("cancelled");
    assert_eq!(error.code(), "download.cancelled");
    assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 0);
}

#[test]
fn an_unauthorized_download_writes_nothing() {
    let server = Server::serve(BODY, "application/octet-stream", 1);
    let directory = tempfile::tempdir().unwrap();
    // A service whose broker has no grant for this origin.
    let broker = Arc::new(EgressBroker::new(
        Arc::new(Policy::for_user_profile(None)),
        Arc::new(LookupPool::new(1, 4).unwrap()),
    ));
    let session = broker.admit(CallerScope::new("agent:test").allowing(&[WebOperation::Download]));
    let service = ResearchService::new(
        broker,
        session,
        ProxySettings::Direct,
        ResearchLimits::default(),
    )
    .unwrap();
    let spec = DownloadSpec::new(server.url("/f.bin"), directory.path());
    let error = service
        .download(&spec, &StreamControl::default())
        .expect_err("refused");
    assert!(error.code().starts_with("egress.deny"), "{}", error.code());
    assert_eq!(server.connections.load(Ordering::Acquire), 0);
    assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 0);
}

#[test]
fn a_body_over_the_limit_is_stopped_and_cleaned_up() {
    let big: &'static [u8] = Box::leak(vec![b'x'; 8192].into_boxed_slice());
    let server = Server::serve(big, "application/octet-stream", 1);
    let directory = tempfile::tempdir().unwrap();
    let service = service(server.port);
    let spec = DownloadSpec::new(server.url("/big.bin"), directory.path()).with_max_bytes(1024);
    let error = service
        .download(&spec, &StreamControl::default())
        .expect_err("too large");
    assert_eq!(error.code(), "download.too_large");
    assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 0);
}

#[test]
fn an_expected_checksum_must_be_hexadecimal() {
    let server = Server::serve(BODY, "application/octet-stream", 1);
    let directory = tempfile::tempdir().unwrap();
    let service = service(server.port);
    let spec = DownloadSpec::new(server.url("/f.bin"), directory.path()).with_checksum("nonsense");
    let error = service
        .download(&spec, &StreamControl::default())
        .expect_err("invalid");
    assert_eq!(error.code(), "download.invalid");
    assert_eq!(server.connections.load(Ordering::Acquire), 0);
}
