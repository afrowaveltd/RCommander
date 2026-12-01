//! Download acceptance tests: a real socket, a real directory, real bytes.
//!
//! Each fixture is a bounded local server; nothing here reaches an external
//! service, and every directory is a temporary directory that is removed with the
//! test.

use super::*;
use crate::contracts::ResearchLimits;
use crate::service::ResearchService;
use rc_core::policy::{Grant, Operation, Policy};
use rc_network::dns::LookupPool;
use rc_network::egress::{CallerScope, EgressBroker, EgressGrant, OriginScope, Scheme, Zone};
use rc_network::http::{ProxySettings, StreamControl};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

/// Read one complete GET request header before answering. A TCP read can
/// return only part of the header, even on loopback.
fn read_request_head(reader: &mut impl Read) -> std::io::Result<()> {
    let mut tail = [0_u8; 4];
    for _ in 0..16 * 1024 {
        let mut byte = [0_u8; 1];
        reader.read_exact(&mut byte)?;
        tail.rotate_left(1);
        tail[3] = byte[0];
        if tail == *b"\r\n\r\n" {
            return Ok(());
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::InvalidData,
        "download fixture request header exceeds limit",
    ))
}

#[test]
fn the_fixture_requires_a_complete_bounded_request_header() {
    let mut request = &b"GET /file HTTP/1.1\r\nHost: local\r\n\r\nrest"[..];
    read_request_head(&mut request).unwrap();
    assert_eq!(request, b"rest");
    let mut partial = &b"GET /file HTTP/1.1\r\nHost: local\r\n"[..];
    assert_eq!(
        read_request_head(&mut partial).unwrap_err().kind(),
        std::io::ErrorKind::UnexpectedEof
    );
    let oversized = vec![b'x'; 16 * 1024 + 1];
    assert_eq!(
        read_request_head(&mut oversized.as_slice())
            .unwrap_err()
            .kind(),
        std::io::ErrorKind::InvalidData
    );
}

/// A server that answers every connection with the same raw body.
struct Server {
    port: u16,
    connections: Arc<AtomicUsize>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl Server {
    fn serve(body: &'static [u8], content_type: &'static str, accept: usize) -> Server {
        Self::serve_length(body, content_type, accept, body.len())
    }

    fn serve_length(
        body: &'static [u8],
        content_type: &'static str,
        accept: usize,
        length: usize,
    ) -> Server {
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
                        // Accepted sockets may inherit the listener's mode.
                        socket.set_nonblocking(false).unwrap();
                        socket
                            .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                            .unwrap();
                        read_request_head(&mut socket).expect("complete fixture request");
                        let head = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nETag: \"v1\"\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            length
                        );
                        let _ = socket.write_all(head.as_bytes());
                        let _ = socket.write_all(body);
                        let _ = socket.shutdown(std::net::Shutdown::Write);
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

fn test_workspace(parent: Option<&Path>) -> tempfile::TempDir {
    let builder = tempfile::Builder::new();
    #[cfg(target_os = "linux")]
    let builder = {
        use std::os::unix::fs::PermissionsExt;
        let mut builder = builder;
        builder.permissions(std::fs::Permissions::from_mode(0o700));
        builder
    };
    match parent {
        Some(parent) => builder.tempdir_in(parent),
        None => builder.tempdir(),
    }
    .unwrap()
}

fn write_policy(workspace: &Path, replace: bool) -> Policy {
    let mut policy = Policy::for_user_profile(None);
    let mut effects = vec![Operation::Write, Operation::Create];
    if replace {
        effects.push(Operation::Delete);
    }
    policy.grant(Grant::new("workspace", "fixture workspace", &effects).root(workspace));
    policy
}

fn service(port: u16, workspace: &Path) -> ResearchService {
    authorized_service(port, workspace, write_policy(workspace, true)).0
}

fn authorized_service(
    port: u16,
    workspace: &Path,
    policy: Policy,
) -> (ResearchService, Arc<EgressBroker>) {
    let broker = Arc::new(EgressBroker::new(
        Arc::new(policy),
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
    let service = ResearchService::new(
        broker.clone(),
        session,
        ProxySettings::Direct,
        ResearchLimits::default(),
    )
    .unwrap()
    .with_download_workspace(workspace)
    .unwrap();
    (service, broker)
}

const BODY: &[u8] = b"artifact bytes for the download test";

#[test]
fn an_artifact_is_streamed_verified_and_placed() {
    let server = Server::serve(BODY, "application/octet-stream", 1);
    let directory = test_workspace(None);
    let service = service(server.port, directory.path());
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
fn an_existing_partial_name_is_never_opened_or_removed() {
    let server = Server::serve(BODY, "application/octet-stream", 1);
    let directory = test_workspace(None);
    let partial = directory.path().join(".release.bin.partial");
    std::fs::write(&partial, b"another process owns this file").unwrap();
    let service = service(server.port, directory.path());
    let spec = DownloadSpec::new(server.url("/release.bin"), directory.path());
    let artifact = service.download(&spec, &StreamControl::default()).unwrap();
    assert_eq!(std::fs::read(&artifact.path).unwrap(), BODY);
    assert_eq!(
        std::fs::read(&partial).unwrap(),
        b"another process owns this file"
    );
}

#[test]
fn a_network_grant_without_local_write_authority_has_no_effects() {
    let server = Server::serve(BODY, "application/octet-stream", 1);
    let directory = test_workspace(None);
    let (service, _) = authorized_service(
        server.port,
        directory.path(),
        Policy::for_user_profile(None),
    );
    let spec = DownloadSpec::new(server.url("/release.bin"), directory.path());
    let denied = service
        .download(&spec, &StreamControl::default())
        .unwrap_err();
    assert_eq!(denied.code(), "download.destination_denied");
    assert_eq!(server.connections.load(Ordering::Acquire), 0);
    assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 0);
}

#[test]
fn a_workspace_does_not_authorize_another_directory_or_replacement() {
    let server = Server::serve(BODY, "application/octet-stream", 0);
    let directory = test_workspace(None);
    let other = test_workspace(None);
    let (service, broker) = authorized_service(
        server.port,
        directory.path(),
        write_policy(directory.path(), false),
    );
    let original = directory.path().join("release.bin");
    std::fs::write(&original, b"original bytes").unwrap();
    let url = server.url("/release.bin");
    let outside = DownloadSpec::new(&url, other.path());
    let replacement = DownloadSpec::new(&url, directory.path()).with_overwrite(Overwrite::Replace);
    for spec in [outside, replacement] {
        assert_eq!(
            service
                .download(&spec, &StreamControl::default())
                .unwrap_err()
                .code(),
            "download.destination_denied"
        );
    }
    assert_eq!(broker.grants()[0].requests, 0);
    assert_eq!(server.connections.load(Ordering::Acquire), 0);
    assert_eq!(std::fs::read(&original).unwrap(), b"original bytes");
    assert_eq!(std::fs::read_dir(other.path()).unwrap().count(), 0);
}

#[test]
fn an_interrupted_replacement_preserves_the_original_and_accounts_for_received_bytes() {
    let server = Server::serve_length(BODY, "application/octet-stream", 1, BODY.len() + 1);
    let directory = test_workspace(None);
    let (service, broker) = authorized_service(
        server.port,
        directory.path(),
        write_policy(directory.path(), true),
    );
    let original = directory.path().join("release.bin");
    std::fs::write(&original, b"original bytes").unwrap();
    let spec = DownloadSpec::new(server.url("/release.bin"), directory.path())
        .with_overwrite(Overwrite::Replace);
    let error = service
        .download(&spec, &StreamControl::default())
        .unwrap_err();
    assert_eq!(error.code(), "download.interrupted");
    assert_eq!(std::fs::read(&original).unwrap(), b"original bytes");
    assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 1);
    assert_eq!(broker.grants()[0].requests, 1);
    assert_eq!(broker.grants()[0].bytes_used, BODY.len() as u64);
}

#[test]
fn a_late_collision_or_revocation_cannot_publish_staged_bytes() {
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    for revocation in [false, true] {
        let directory = test_workspace(None);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = listener.local_addr().unwrap();
        let (resume, wait_resume) = mpsc::channel();
        let server = std::thread::spawn(move || {
            let until = Instant::now() + Duration::from_secs(3);
            let mut socket = loop {
                match listener.accept() {
                    Ok((socket, _)) => break socket,
                    Err(error)
                        if error.kind() == std::io::ErrorKind::WouldBlock
                            && Instant::now() < until =>
                    {
                        std::thread::sleep(Duration::from_millis(5))
                    }
                    Err(error) => panic!("download fixture: {error}"),
                }
            };
            socket.set_nonblocking(false).unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            read_request_head(&mut socket).expect("complete fixture request");
            socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 8\r\n\r\npart")
                .unwrap();
            wait_resume.recv_timeout(Duration::from_secs(4)).unwrap();
            let _ = socket.write_all(b"rest");
            let _ = socket.shutdown(std::net::Shutdown::Write);
        });
        let (service, broker) = authorized_service(
            address.port(),
            directory.path(),
            write_policy(directory.path(), false),
        );
        let spec = DownloadSpec::new(format!("http://{address}/release.bin"), directory.path());
        let final_path = directory.path().join("release.bin");
        std::thread::scope(|scope| {
            let (staged, wait_staged) = mpsc::channel();
            let service = &service;
            let spec = &spec;
            let worker = scope.spawn(move || {
                service.download_observed(spec, &StreamControl::default(), |bytes| {
                    if bytes == 4 {
                        staged.send(()).unwrap();
                    }
                })
            });
            wait_staged.recv_timeout(Duration::from_secs(3)).unwrap();
            if revocation {
                assert!(broker.revoke("artifacts"));
            } else {
                std::fs::write(&final_path, b"other writer").unwrap();
            }
            resume.send(()).unwrap();
            let error = worker.join().unwrap().unwrap_err();
            assert_eq!(
                error.code(),
                if revocation {
                    "download.cancelled"
                } else {
                    "download.exists"
                }
            );
        });
        server.join().unwrap();
        assert_eq!(broker.grants()[0].requests, 1);
        if revocation {
            assert!((4..=8).contains(&broker.grants()[0].bytes_used));
            assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 0);
        } else {
            assert_eq!(broker.grants()[0].bytes_used, 8);
            assert_eq!(std::fs::read(final_path).unwrap(), b"other writer");
            assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 1);
        }
    }
}

#[cfg(target_os = "linux")]
#[test]
fn linked_destinations_and_existing_links_are_refused() {
    use std::os::unix::fs::symlink;

    let server = Server::serve(BODY, "application/octet-stream", 0);
    let directory = test_workspace(None);
    let other = test_workspace(None);
    let target = other.path().join("original.bin");
    std::fs::write(&target, b"untouched").unwrap();
    let linked_dir = directory.path().join("linked");
    symlink(other.path(), &linked_dir).unwrap();
    let linked_file = directory.path().join("release.bin");
    symlink(&target, &linked_file).unwrap();
    let url = server.url("/release.bin");
    let (service, broker) = authorized_service(
        server.port,
        directory.path(),
        write_policy(directory.path(), true),
    );
    let dir_spec = DownloadSpec::new(&url, &linked_dir);
    assert_eq!(
        service
            .download(&dir_spec, &StreamControl::default())
            .unwrap_err()
            .code(),
        "download.destination"
    );
    assert_eq!(broker.grants()[0].requests, 0);
    let file_spec = DownloadSpec::new(&url, directory.path()).with_overwrite(Overwrite::Replace);
    assert_eq!(
        service
            .download(&file_spec, &StreamControl::default())
            .unwrap_err()
            .code(),
        "download.destination_denied"
    );
    assert_eq!(broker.grants()[0].requests, 0);
    assert_eq!(std::fs::read_link(linked_file).unwrap(), target);
    assert_eq!(std::fs::read(target).unwrap(), b"untouched");
    assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 2);
}

#[cfg(windows)]
#[test]
fn a_windows_junction_is_refused_before_egress() {
    let server = Server::serve(BODY, "application/octet-stream", 0);
    let workspace = test_workspace(None);
    let outside = test_workspace(None);
    let junction = workspace.path().join("junction");
    let output = std::process::Command::new("cmd.exe")
        .args(["/D", "/C", "mklink", "/J"])
        .arg(&junction)
        .arg(outside.path())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let (service, broker) = authorized_service(
        server.port,
        workspace.path(),
        write_policy(workspace.path(), false),
    );
    let spec = DownloadSpec::new(server.url("/release.bin"), &junction);
    assert_eq!(
        service
            .download(&spec, &StreamControl::default())
            .unwrap_err()
            .code(),
        "download.destination"
    );
    assert_eq!(broker.grants()[0].requests, 0);
    assert_eq!(std::fs::read_dir(outside.path()).unwrap().count(), 0);
    std::fs::remove_dir(junction).unwrap();
}

#[test]
fn a_matching_checksum_is_recorded_and_a_mismatch_places_nothing() {
    let server = Server::serve(BODY, "application/octet-stream", 2);
    let directory = test_workspace(None);
    let service = service(server.port, directory.path());
    let good = format!("{:x}", Sha256::digest(BODY));
    let spec = DownloadSpec::new(server.url("/f.bin"), directory.path()).with_checksum(&good);
    let artifact = service
        .download(&spec, &StreamControl::default())
        .expect("downloaded");
    assert_eq!(artifact.checksum_matches, Some(true));
    assert_eq!(artifact.sha256, good);

    let other = test_workspace(Some(directory.path()));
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
    let directory = test_workspace(None);
    let service = service(server.port, directory.path());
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
    let directory = test_workspace(None);
    let service = service(server.port, directory.path());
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
    let directory = test_workspace(None);
    let outside = directory.path().parent().unwrap().to_path_buf();
    let service = service(server.port, directory.path());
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
    let directory = test_workspace(None);
    let file = directory.path().join("not-a-dir");
    std::fs::write(&file, b"x").unwrap();
    let service = service(server.port, directory.path());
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
    let directory = test_workspace(None);
    let service = service(server.port, directory.path());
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
    let directory = test_workspace(None);
    // A service whose broker has no grant for this origin.
    let broker = Arc::new(EgressBroker::new(
        Arc::new(write_policy(directory.path(), false)),
        Arc::new(LookupPool::new(1, 4).unwrap()),
    ));
    let session = broker.admit(CallerScope::new("agent:test").allowing(&[WebOperation::Download]));
    let service = ResearchService::new(
        broker,
        session,
        ProxySettings::Direct,
        ResearchLimits::default(),
    )
    .unwrap()
    .with_download_workspace(directory.path())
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
    let directory = test_workspace(None);
    let service = service(server.port, directory.path());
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
    let directory = test_workspace(None);
    let service = service(server.port, directory.path());
    let spec = DownloadSpec::new(server.url("/f.bin"), directory.path()).with_checksum("nonsense");
    let error = service
        .download(&spec, &StreamControl::default())
        .expect_err("invalid");
    assert_eq!(error.code(), "download.invalid");
    assert_eq!(server.connections.load(Ordering::Acquire), 0);
}
