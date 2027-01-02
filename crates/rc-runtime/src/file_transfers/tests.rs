use super::*;
use rc_core::ops::{self, CancelToken, PublicationPoint, TransferFault};
use std::fs;
use std::sync::atomic::AtomicBool;

fn fixture() -> (tempfile::TempDir, FileTransferService, RoutingAuthorization) {
    let dir = tempfile::tempdir().unwrap();
    let profile = dir.path().join("profile");
    fs::create_dir_all(&profile).unwrap();
    let profile_id = crate::session_store::profile_identity(&profile);
    let store = SqliteTaskStore::open_for_profile(
        profile.join(crate::session_store::SESSION_DATABASE_FILE),
        &profile_id,
    )
    .unwrap();
    let service = FileTransferService::new(store, profile_id, Some(dir.path().join("orders")));
    (dir, service, RoutingAuthorization::owner())
}

fn write(path: &Path, bytes: &[u8]) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, bytes).unwrap();
}

#[cfg(windows)]
fn lock_for_read(path: &Path) -> fs::File {
    use std::os::windows::fs::OpenOptionsExt;
    fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(path)
        .unwrap()
}

#[cfg(unix)]
fn lock_for_read(path: &Path) -> fs::File {
    use std::os::unix::fs::PermissionsExt;
    let handle = fs::File::open(path).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o000)).unwrap();
    handle
}

#[cfg(windows)]
fn unlock(path: &Path, handle: fs::File) {
    drop(handle);
    let _ = path;
}

#[cfg(unix)]
fn unlock(path: &Path, handle: fs::File) {
    use std::os::unix::fs::PermissionsExt;
    drop(handle);
    fs::set_permissions(path, fs::Permissions::from_mode(0o644)).unwrap();
}

fn wait(service: &FileTransferService, _auth: &RoutingAuthorization, id: u64) -> FileTransferJob {
    service.wait_for_job(id).unwrap()
}

fn copy_job(
    service: &FileTransferService,
    auth: &RoutingAuthorization,
    sources: Vec<PathBuf>,
    destination: &Path,
    adjust: impl FnOnce(&mut TransferJobOptions),
) -> u64 {
    let mut request = TransferRequest::new(TransferKind::Copy, sources, destination.to_path_buf());
    adjust(&mut request.options);
    let job = service.create_job(auth, request, 1_980_000_000).unwrap();
    let id = job.id();
    if job.state() != TransferJobState::Failed {
        service.start_job(auth, id, 1_980_000_001).unwrap();
    }
    id
}

fn assert_no_temp_files(dir: &Path) {
    for entry in fs::read_dir(dir).unwrap().filter_map(Result::ok) {
        let name = entry.file_name().to_string_lossy().to_string();
        assert!(!name.contains(".rcux-"), "leftover temp file: {name}");
    }
}

#[test]
fn locked_second_of_1000_files_copies_999_and_retries_only_the_locked_one() {
    let (dir, service, auth) = fixture();
    let src = dir.path().join("src");
    let dest = dir.path().join("dest");
    fs::create_dir_all(&src).unwrap();
    fs::create_dir_all(&dest).unwrap();
    for index in 0..1000 {
        write(&src.join(format!("f{index:04}.txt")), b"content");
    }
    let locked_path = src.join("f0001.txt");
    let locked = lock_for_read(&locked_path);
    let job_id = copy_job(&service, &auth, vec![src.clone()], &dest, |options| {
        options.max_attempts = 2;
        options.retry_backoff_ms = 0;
        options.overwrite = OverwriteMode::Overwrite;
    });
    let job = wait(&service, &auth, job_id);
    assert_eq!(
        job.state(),
        TransferJobState::Partial,
        "{:?}",
        job.grouped_exceptions()
    );
    assert_eq!(job.failed_items, 1);
    assert_eq!(job.skipped_items, 0);
    assert_eq!(job.succeeded_items, 1000);
    let failed = job
        .items
        .iter()
        .find(|item| item.state == TransferItemState::Failed)
        .unwrap();
    assert!(failed.source_path.ends_with("f0001.txt"));
    assert_eq!(failed.attempts, 2);
    assert_eq!(
        failed.error_code.as_deref(),
        Some("locked_or_permission_denied")
    );
    assert_eq!(job.grouped_exceptions().len(), 1);
    assert_eq!(fs::read_dir(dest.join("src")).unwrap().count(), 999);
    assert!(!dest.join("src/f0001.txt").exists());
    unlock(&locked_path, locked);
    let reviewed = service
        .bulk_action(
            &auth,
            job_id,
            TransferBulkAction::RetryFailed,
            1_980_000_100,
        )
        .unwrap();
    assert_eq!(reviewed.state(), TransferJobState::Paused);
    assert_eq!(reviewed.failed_items, 0);
    service.resume_job(&auth, job_id, 1_980_000_101).unwrap();
    let done = wait(&service, &auth, job_id);
    assert_eq!(
        done.state(),
        TransferJobState::Completed,
        "{:?}",
        done.grouped_exceptions()
    );
    assert_eq!(fs::read_dir(dest.join("src")).unwrap().count(), 1000);
    assert_eq!(fs::read(dest.join("src/f0001.txt")).unwrap(), b"content");
    assert_eq!(
        done.items
            .iter()
            .filter(|item| item.state == TransferItemState::Succeeded)
            .count(),
        1001
    );
}

#[test]
fn nested_failure_continues_healthy_siblings_and_stop_on_error_is_separate() {
    let (dir, service, auth) = fixture();
    let src = dir.path().join("tree");
    let dest = dir.path().join("dest");
    fs::create_dir_all(src.join("nested")).unwrap();
    fs::create_dir_all(&dest).unwrap();
    write(&src.join("top.txt"), b"top");
    write(&src.join("nested/locked.txt"), b"locked");
    write(&src.join("nested/healthy.txt"), b"healthy");
    let locked_path = src.join("nested/locked.txt");
    let locked = lock_for_read(&locked_path);
    let job_id = copy_job(&service, &auth, vec![src.clone()], &dest, |options| {
        options.max_attempts = 1;
        options.retry_backoff_ms = 0;
    });
    let job = wait(&service, &auth, job_id);
    assert_eq!(job.state(), TransferJobState::Partial);
    assert_eq!(fs::read(dest.join("tree/top.txt")).unwrap(), b"top");
    assert_eq!(
        fs::read(dest.join("tree/nested/healthy.txt")).unwrap(),
        b"healthy"
    );
    assert!(!dest.join("tree/nested/locked.txt").exists());
    assert_eq!(job.grouped_exceptions().len(), 1);
    unlock(&locked_path, locked);

    let stop_src = dir.path().join("stop-src");
    let stop_dest = dir.path().join("stop-dest");
    fs::create_dir_all(&stop_src).unwrap();
    fs::create_dir_all(&stop_dest).unwrap();
    write(&stop_src.join("a.txt"), b"a");
    write(&stop_src.join("b.txt"), b"b");
    write(&stop_src.join("c.txt"), b"c");
    let locked_b = lock_for_read(&stop_src.join("b.txt"));
    let mut request = TransferRequest::new(
        TransferKind::Copy,
        vec![
            stop_src.join("a.txt"),
            stop_src.join("b.txt"),
            stop_src.join("c.txt"),
        ],
        stop_dest.clone(),
    );
    request.options.stop_on_error = true;
    request.options.max_attempts = 1;
    request.options.retry_backoff_ms = 0;
    let job = service.create_job(&auth, request, 1_980_000_200).unwrap();
    let id = job.id();
    service.start_job(&auth, id, 1_980_000_201).unwrap();
    let stopped = wait(&service, &auth, id);
    unlock(&stop_src.join("b.txt"), locked_b);
    assert_eq!(stopped.state(), TransferJobState::Partial);
    assert_eq!(stopped.record.reason.as_deref(), Some("stop_on_error"));
    assert!(stop_dest.join("a.txt").exists());
    assert!(!stop_dest.join("c.txt").exists());
    assert_eq!(stopped.not_run_items, 1);
}

#[test]
fn collisions_append_and_competing_jobs_follow_documented_semantics() {
    let (dir, service, auth) = fixture();
    let src = dir.path().join("src.txt");
    write(&src, b"new");
    let run_mode = |mode: OverwriteMode, name: &str| {
        let dest = dir.path().join(name);
        fs::create_dir_all(&dest).unwrap();
        let target = dest.join("src.txt");
        write(&target, b"old");
        let id = copy_job(&service, &auth, vec![src.clone()], &dest, |options| {
            options.overwrite = mode;
            options.max_attempts = 1;
        });
        let job = wait(&service, &auth, id);
        (job, target)
    };
    let (skip_job, skip_target) = run_mode(OverwriteMode::Skip, "skip");
    assert_eq!(skip_job.state(), TransferJobState::Partial);
    assert_eq!(fs::read(&skip_target).unwrap(), b"old");
    assert_eq!(skip_job.skipped_items, 1);
    let (rename_job, rename_target) = run_mode(OverwriteMode::Rename, "rename");
    assert_eq!(
        rename_job.state(),
        TransferJobState::Completed,
        "{rename_job:?}"
    );
    assert_eq!(fs::read(&rename_target).unwrap(), b"old");
    assert_eq!(
        fs::read(rename_target.parent().unwrap().join("src (2).txt")).unwrap(),
        b"new"
    );
    let (fail_job, fail_target) = run_mode(OverwriteMode::Fail, "fail");
    assert_eq!(fail_job.state(), TransferJobState::Partial);
    assert_eq!(fs::read(&fail_target).unwrap(), b"old");
    let (replace_job, replace_target) = run_mode(OverwriteMode::Overwrite, "replace");
    assert_eq!(
        replace_job.state(),
        TransferJobState::Completed,
        "{replace_job:?}"
    );
    assert_eq!(fs::read(&replace_target).unwrap(), b"new");
    let (append_job, append_target) = run_mode(OverwriteMode::Append, "append");
    assert_eq!(
        append_job.state(),
        TransferJobState::Completed,
        "{append_job:?}"
    );
    assert_eq!(fs::read(&append_target).unwrap(), b"oldnew");

    let comp_src_a = dir.path().join("comp-a/race.txt");
    let comp_src_b = dir.path().join("comp-b/race.txt");
    write(&comp_src_a, b"first");
    write(&comp_src_b, b"second");
    let comp_dest = dir.path().join("comp-dest");
    fs::create_dir_all(&comp_dest).unwrap();
    let job_a = service
        .create_job(
            &auth,
            TransferRequest::new(TransferKind::Copy, vec![comp_src_a], comp_dest.clone()),
            1_980_000_300,
        )
        .unwrap();
    let job_b = service
        .create_job(
            &auth,
            TransferRequest::new(TransferKind::Copy, vec![comp_src_b], comp_dest.clone()),
            1_980_000_301,
        )
        .unwrap();
    service.start_job(&auth, job_a.id(), 1_980_000_302).unwrap();
    service.start_job(&auth, job_b.id(), 1_980_000_303).unwrap();
    let done_a = wait(&service, &auth, job_a.id());
    let done_b = wait(&service, &auth, job_b.id());
    assert!(
        done_a.state() == TransferJobState::Completed
            || done_b.state() == TransferJobState::Completed
    );
    assert!(
        done_a.state() == TransferJobState::Partial || done_b.state() == TransferJobState::Partial,
        "a={:?} b={:?} items_a={:?} items_b={:?}",
        done_a.state(),
        done_b.state(),
        done_a
            .items
            .iter()
            .map(|i| (i.state, i.error_code.clone()))
            .collect::<Vec<_>>(),
        done_b
            .items
            .iter()
            .map(|i| (i.state, i.error_code.clone()))
            .collect::<Vec<_>>()
    );
    let contents = fs::read(comp_dest.join("race.txt")).unwrap();
    assert!(contents == b"first" || contents == b"second");
}

#[test]
fn target_changed_after_approval_requires_new_approval_and_same_file_is_refused() {
    let (dir, service, auth) = fixture();
    let src = dir.path().join("src.txt");
    let dest = dir.path().join("dest");
    fs::create_dir_all(&dest).unwrap();
    write(&src, b"new");
    write(&dest.join("src.txt"), b"old");
    let mut request = TransferRequest::new(TransferKind::Copy, vec![src.clone()], dest.clone());
    request.options.overwrite = OverwriteMode::Overwrite;
    request.options.max_attempts = 1;
    let job = service.create_job(&auth, request, 1_980_000_400).unwrap();
    write(&dest.join("src.txt"), b"changed-outside");
    service.start_job(&auth, job.id(), 1_980_000_401).unwrap();
    let done = wait(&service, &auth, job.id());
    assert_eq!(done.state(), TransferJobState::Partial);
    assert_eq!(fs::read(dest.join("src.txt")).unwrap(), b"changed-outside");
    let failed = done
        .items
        .iter()
        .find(|item| item.state == TransferItemState::Failed)
        .unwrap();
    assert_eq!(failed.error_code.as_deref(), Some("target_changed"));
    let reviewed = service
        .bulk_action(
            &auth,
            job.id(),
            TransferBulkAction::ApproveReplacements,
            1_980_000_402,
        )
        .unwrap();
    assert_eq!(reviewed.state(), TransferJobState::Paused);
    service.resume_job(&auth, job.id(), 1_980_000_403).unwrap();
    let final_job = wait(&service, &auth, job.id());
    assert_eq!(
        final_job.state(),
        TransferJobState::Completed,
        "{:?}",
        final_job.grouped_exceptions()
    );
    assert_eq!(fs::read(dest.join("src.txt")).unwrap(), b"new");

    let same_dest = dir.path().join("same");
    fs::create_dir_all(&same_dest).unwrap();
    write(&same_dest.join("self.txt"), b"self");
    let same_job = service
        .create_job(
            &auth,
            TransferRequest::new(
                TransferKind::Copy,
                vec![same_dest.join("self.txt")],
                same_dest.clone(),
            ),
            1_980_000_410,
        )
        .unwrap();
    service
        .start_job(&auth, same_job.id(), 1_980_000_411)
        .unwrap();
    let same_done = wait(&service, &auth, same_job.id());
    assert_eq!(same_done.state(), TransferJobState::Partial);
    assert_eq!(
        same_done
            .items
            .iter()
            .find(|item| item.state == TransferItemState::Failed)
            .and_then(|item| item.error_code.as_deref()),
        Some("same_file")
    );
    assert_eq!(fs::read(same_dest.join("self.txt")).unwrap(), b"self");
    let inside_src = dir.path().join("inside-tree");
    fs::create_dir_all(&inside_src).unwrap();
    write(&inside_src.join("a.txt"), b"a");
    let inside_job = service
        .create_job(
            &auth,
            TransferRequest::new(
                TransferKind::Copy,
                vec![inside_src.clone()],
                inside_src.join("nested-out"),
            ),
            1_980_000_420,
        )
        .unwrap();
    assert_eq!(inside_job.state(), TransferJobState::Failed);
    assert_eq!(
        inside_job.record.reason.as_deref(),
        Some("destination_inside_source")
    );
    assert!(!inside_src.join("nested-out").exists());
}

#[test]
fn cancellation_mid_overwrite_preserves_destination_and_reports_stopping_then_stopped() {
    let (dir, service, auth) = fixture();
    let src = dir.path().join("big.bin");
    let dest = dir.path().join("dest");
    fs::create_dir_all(&dest).unwrap();
    write(&src, &vec![7u8; 2_000_000]);
    write(&dest.join("big.bin"), b"old-content");
    let mut request = TransferRequest::new(TransferKind::Copy, vec![src.clone()], dest.clone());
    request.options.overwrite = OverwriteMode::Overwrite;
    request.options.rate_limit_bytes_per_sec = Some(128 * 1024);
    request.options.max_attempts = 1;
    let job = service.create_job(&auth, request, 1_980_000_500).unwrap();
    service.start_job(&auth, job.id(), 1_980_000_501).unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let snapshot = service.get_job(&auth, job.id()).unwrap().unwrap();
        if snapshot.bytes_done > 0 || snapshot.state() == TransferJobState::Completed {
            break;
        }
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    service
        .request_stop(&auth, job.id(), 1_980_000_502)
        .unwrap();
    let stopping = service.get_job(&auth, job.id()).unwrap().unwrap();
    assert!(matches!(
        stopping.state(),
        TransferJobState::Stopping | TransferJobState::Stopped
    ));
    let stopped = wait(&service, &auth, job.id());
    assert_eq!(stopped.state(), TransferJobState::Stopped);
    assert_eq!(fs::read(dest.join("big.bin")).unwrap(), b"old-content");
    assert_eq!(fs::read(&src).unwrap().len(), 2_000_000);
    assert_no_temp_files(&dest);
    // Stale cancellation after the worker observed the stop is refused, not signalled again.
    assert_eq!(
        service
            .request_stop(&auth, job.id(), 1_980_000_503)
            .unwrap_err()
            .code(),
        "transfer_state_invalid"
    );
    assert_eq!(
        service.get_job(&auth, job.id()).unwrap().unwrap().state(),
        TransferJobState::Stopped
    );
}

#[test]
fn failed_flush_and_corrupt_verification_preserve_destination_and_surface_errors() {
    let (dir, service, auth) = fixture();
    let src = dir.path().join("src.bin");
    let dest = dir.path().join("dest");
    fs::create_dir_all(&dest).unwrap();
    write(&src, b"new-content");
    write(&dest.join("src.bin"), b"old-content");
    for (fault, expected_code) in [
        (TransferFault::FailFlush, "io_error"),
        (TransferFault::CorruptWrittenData, "verification_failed"),
    ] {
        let mut request = TransferRequest::new(TransferKind::Copy, vec![src.clone()], dest.clone());
        request.options.overwrite = OverwriteMode::Overwrite;
        request.options.verify = true;
        request.options.max_attempts = 1;
        request.options.fault = Some(fault);
        let job = service.create_job(&auth, request, 1_980_000_600).unwrap();
        service.start_job(&auth, job.id(), 1_980_000_601).unwrap();
        let done = wait(&service, &auth, job.id());
        assert_eq!(done.state(), TransferJobState::Partial, "{fault:?}");
        let failed = done
            .items
            .iter()
            .find(|item| item.state == TransferItemState::Failed)
            .unwrap();
        assert_eq!(
            failed.error_code.as_deref(),
            Some(expected_code),
            "{fault:?}"
        );
        assert_eq!(fs::read(dest.join("src.bin")).unwrap(), b"old-content");
        assert_eq!(fs::read(&src).unwrap(), b"new-content");
        assert_no_temp_files(&dest);
    }
}

#[test]
fn restart_mid_copy_resumes_without_duplicate_effects() {
    let (dir, service, auth) = fixture();
    let src = dir.path().join("src");
    let dest = dir.path().join("dest");
    fs::create_dir_all(&src).unwrap();
    fs::create_dir_all(&dest).unwrap();
    for index in 0..12 {
        write(
            &src.join(format!("f{index:02}.bin")),
            &vec![index as u8; 200_000],
        );
    }
    let mut request = TransferRequest::new(TransferKind::Copy, vec![src.clone()], dest.clone());
    request.options.rate_limit_bytes_per_sec = Some(512 * 1024);
    request.options.max_attempts = 2;
    request.options.retry_backoff_ms = 0;
    let job = service.create_job(&auth, request, 1_980_000_700).unwrap();
    service.start_job(&auth, job.id(), 1_980_000_701).unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let snapshot = service.get_job(&auth, job.id()).unwrap().unwrap();
        if snapshot.bytes_done > 0 {
            break;
        }
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    service.simulate_crash_for_test();
    let profile_path = dir.path().join("profile");
    let profile_id = crate::session_store::profile_identity(&profile_path);
    let store2 = SqliteTaskStore::open_for_profile(
        profile_path.join(crate::session_store::SESSION_DATABASE_FILE),
        &profile_id,
    )
    .unwrap();
    let service2 = FileTransferService::new(store2, profile_id, Some(dir.path().join("orders")));
    let auth2 = RoutingAuthorization::owner();
    let recovered = service2.reconcile_startup(1_980_000_710).unwrap();
    assert!(!recovered.is_empty());
    let paused = service2.get_job(&auth2, job.id()).unwrap().unwrap();
    assert_eq!(paused.state(), TransferJobState::Paused);
    assert_eq!(paused.record.reason.as_deref(), Some("interrupted"));
    service2
        .resume_job(&auth2, job.id(), 1_980_000_711)
        .unwrap();
    let done = wait(&service2, &auth2, job.id());
    assert_eq!(
        done.state(),
        TransferJobState::Completed,
        "{:?}",
        done.grouped_exceptions()
    );
    let copied_root = dest.join("src");
    let files: Vec<_> = fs::read_dir(&copied_root)
        .unwrap()
        .filter_map(Result::ok)
        .collect();
    assert_eq!(files.len(), 12);
    for index in 0..12 {
        let bytes = fs::read(copied_root.join(format!("f{index:02}.bin"))).unwrap();
        assert_eq!(bytes.len(), 200_000);
        assert!(bytes.iter().all(|b| *b == index as u8));
    }
    assert_no_temp_files(&copied_root);
}

#[test]
fn move_crash_after_publication_recovers_cleanup_without_second_copy() {
    let (dir, service, auth) = fixture();
    let src = dir.path().join("src.txt");
    let dest = dir.path().join("dest");
    fs::create_dir_all(&dest).unwrap();
    write(&src, b"move-me");
    let mut request = TransferRequest::new(TransferKind::Move, vec![src.clone()], dest.clone());
    request.options.force_cross_device = true;
    request.options.fault = Some(TransferFault::FailSourceCleanup);
    request.options.max_attempts = 1;
    let job = service.create_job(&auth, request, 1_980_000_800).unwrap();
    service.start_job(&auth, job.id(), 1_980_000_801).unwrap();
    let partial = wait(&service, &auth, job.id());
    assert_eq!(partial.state(), TransferJobState::Partial);
    assert!(src.exists());
    assert_eq!(fs::read(dest.join("src.txt")).unwrap(), b"move-me");
    let failed = partial
        .items
        .iter()
        .find(|item| item.state == TransferItemState::Failed)
        .unwrap();
    assert_eq!(failed.error_code.as_deref(), Some("both_copies_remain"));
    assert!(failed.published);
    assert!(
        failed
            .error_message
            .as_deref()
            .unwrap_or_default()
            .contains("both copies")
    );
    service
        .set_fault_for_test(&auth, job.id(), None, 1_980_000_810)
        .unwrap();
    service
        .bulk_action(
            &auth,
            job.id(),
            TransferBulkAction::RetryFailed,
            1_980_000_811,
        )
        .unwrap();
    service.resume_job(&auth, job.id(), 1_980_000_812).unwrap();
    let done = wait(&service, &auth, job.id());
    assert_eq!(
        done.state(),
        TransferJobState::Completed,
        "{:?}",
        done.grouped_exceptions()
    );
    assert!(!src.exists());
    assert_eq!(fs::read(dest.join("src.txt")).unwrap(), b"move-me");
}

#[test]
fn source_changed_while_paused_is_detected_and_requires_explicit_retry() {
    let (dir, service, auth) = fixture();
    let src = dir.path().join("src");
    let dest = dir.path().join("dest");
    fs::create_dir_all(&src).unwrap();
    fs::create_dir_all(&dest).unwrap();
    write(&src.join("a.txt"), b"a-original");
    write(&src.join("b.txt"), b"b-original");
    let request = TransferRequest::new(
        TransferKind::Copy,
        vec![src.join("a.txt"), src.join("b.txt")],
        dest.clone(),
    );
    let job = service.create_job(&auth, request, 1_980_000_900).unwrap();
    service.pause_job(&auth, job.id(), 1_980_000_901).unwrap();
    write(&src.join("a.txt"), b"a-changed-before-resume");
    service.resume_job(&auth, job.id(), 1_980_000_902).unwrap();
    let partial = wait(&service, &auth, job.id());
    assert_eq!(partial.state(), TransferJobState::Partial);
    assert_eq!(fs::read(dest.join("b.txt")).unwrap(), b"b-original");
    assert!(!dest.join("a.txt").exists());
    let failed = partial
        .items
        .iter()
        .find(|item| item.state == TransferItemState::Failed)
        .unwrap();
    assert_eq!(failed.error_code.as_deref(), Some("source_changed"));
    service
        .bulk_action(
            &auth,
            job.id(),
            TransferBulkAction::RetryFailed,
            1_980_000_903,
        )
        .unwrap();
    service.resume_job(&auth, job.id(), 1_980_000_904).unwrap();
    let done = wait(&service, &auth, job.id());
    assert_eq!(
        done.state(),
        TransferJobState::Completed,
        "{:?}",
        done.grouped_exceptions()
    );
    assert_eq!(
        fs::read(dest.join("a.txt")).unwrap(),
        b"a-changed-before-resume"
    );
}

#[test]
fn different_profile_and_revoked_caller_cannot_inspect_resume_or_cancel() {
    let (dir, service, auth) = fixture();
    let src = dir.path().join("src.txt");
    let dest = dir.path().join("dest");
    fs::create_dir_all(&dest).unwrap();
    write(&src, b"private");
    let job = service
        .create_job(
            &auth,
            TransferRequest::new(TransferKind::Copy, vec![src], dest.clone()),
            1_980_001_000,
        )
        .unwrap();
    let profile_b = dir.path().join("profile-b");
    fs::create_dir_all(&profile_b).unwrap();
    let profile_b_id = crate::session_store::profile_identity(&profile_b);
    let store_b = SqliteTaskStore::open_for_profile(
        profile_b.join(crate::session_store::SESSION_DATABASE_FILE),
        &profile_b_id,
    )
    .unwrap();
    let service_b = FileTransferService::new(store_b, profile_b_id, None);
    let owner_b = RoutingAuthorization::owner();
    assert!(service_b.get_job(&owner_b, job.id()).unwrap().is_none());
    assert_eq!(
        service_b
            .resume_job(&owner_b, job.id(), 1_980_001_001)
            .unwrap_err()
            .code(),
        "transfer_job_not_found"
    );
    assert_eq!(
        service_b
            .request_stop(&owner_b, job.id(), 1_980_001_002)
            .unwrap_err()
            .code(),
        "transfer_job_not_found"
    );
    assert!(service_b.list_jobs(&owner_b).unwrap().is_empty());
    let revoked = RoutingAuthorization::owner().with_revocation(Arc::new(AtomicBool::new(true)));
    assert_eq!(
        service.get_job(&revoked, job.id()).unwrap_err().code(),
        "authorization_revoked"
    );
    assert_eq!(
        service
            .request_stop(&revoked, job.id(), 1_980_001_003)
            .unwrap_err()
            .code(),
        "authorization_revoked"
    );
    let unchanged = service.get_job(&auth, job.id()).unwrap().unwrap();
    assert_eq!(unchanged.state(), TransferJobState::Queued);
    assert!(!dest.join("src.txt").exists());
    let external = RoutingAuthorization::external("agent:qwen", Default::default());
    assert_eq!(
        service
            .start_job(&external, job.id(), 1_980_001_004)
            .unwrap_err()
            .code(),
        "owner_required"
    );
}

#[test]
fn destination_loss_pauses_affected_job_while_independent_job_completes() {
    let (dir, service, auth) = fixture();
    let src_a = dir.path().join("a.txt");
    let src_b = dir.path().join("b.txt");
    let dest_a = dir.path().join("dest-a");
    let dest_b = dir.path().join("dest-b");
    fs::create_dir_all(&dest_a).unwrap();
    fs::create_dir_all(&dest_b).unwrap();
    write(&src_a, b"a");
    write(&src_b, b"b");
    let job_a = service
        .create_job(
            &auth,
            TransferRequest::new(TransferKind::Copy, vec![src_a.clone()], dest_a.clone()),
            1_980_001_100,
        )
        .unwrap();
    let moved_aside = dir.path().join("dest-a-unplugged");
    fs::rename(&dest_a, &moved_aside).unwrap();
    service.start_job(&auth, job_a.id(), 1_980_001_101).unwrap();
    let paused = wait(&service, &auth, job_a.id());
    assert_eq!(paused.state(), TransferJobState::Paused);
    assert_eq!(paused.record.reason.as_deref(), Some("destination_lost"));
    assert!(!dest_a.exists());
    let job_b = copy_job(&service, &auth, vec![src_b.clone()], &dest_b, |options| {
        options.max_attempts = 1;
    });
    let done_b = wait(&service, &auth, job_b);
    assert_eq!(done_b.state(), TransferJobState::Completed);
    assert_eq!(fs::read(dest_b.join("b.txt")).unwrap(), b"b");
    fs::rename(&moved_aside, &dest_a).unwrap();
    service
        .resume_job(&auth, job_a.id(), 1_980_001_110)
        .unwrap();
    let done_a = wait(&service, &auth, job_a.id());
    assert_eq!(
        done_a.state(),
        TransferJobState::Completed,
        "{:?}",
        done_a.grouped_exceptions()
    );
    assert_eq!(fs::read(dest_a.join("a.txt")).unwrap(), b"a");
}

#[test]
fn substituted_volume_insufficient_space_and_media_error_pause_safely() {
    let (dir, service, auth) = fixture();
    let src = dir.path().join("src.bin");
    let dest = dir.path().join("dest");
    fs::create_dir_all(&dest).unwrap();
    write(&src, b"payload");
    let job = service
        .create_job(
            &auth,
            TransferRequest::new(TransferKind::Copy, vec![src.clone()], dest.clone()),
            1_980_001_200,
        )
        .unwrap();
    service.pause_job(&auth, job.id(), 1_980_001_201).unwrap();
    let mut record = service.load_record(job.id()).unwrap().unwrap();
    record.destination_identity = "winvol:999999".into();
    service.save_record(&mut record).unwrap();
    assert_eq!(
        service
            .resume_job(&auth, job.id(), 1_980_001_202)
            .unwrap_err()
            .code(),
        "destination_changed"
    );
    assert!(!dest.join("src.bin").exists());
    record.destination_identity = destination_identity(&dest);
    record.state = TransferJobState::Paused;
    record.reason = None;
    service.save_record(&mut record).unwrap();
    service.resume_job(&auth, job.id(), 1_980_001_203).unwrap();
    wait(&service, &auth, job.id());

    // A different directory substituted at the same path on the same volume is also refused
    // because destination identity includes both volume and directory identity.
    let dest_sub = dir.path().join("dest-sub");
    fs::create_dir_all(&dest_sub).unwrap();
    let sub_src = dir.path().join("sub-src.bin");
    write(&sub_src, b"substitute");
    let sub_job = service
        .create_job(
            &auth,
            TransferRequest::new(TransferKind::Copy, vec![sub_src.clone()], dest_sub.clone()),
            1_980_001_204,
        )
        .unwrap();
    service
        .pause_job(&auth, sub_job.id(), 1_980_001_205)
        .unwrap();
    let moved = dir.path().join("dest-sub-old");
    fs::rename(&dest_sub, &moved).unwrap();
    fs::create_dir_all(&dest_sub).unwrap();
    assert_eq!(
        service
            .resume_job(&auth, sub_job.id(), 1_980_001_206)
            .unwrap_err()
            .code(),
        "destination_changed"
    );
    assert!(!dest_sub.join("sub-src.bin").exists());

    for (fault, expected_reason) in [
        (TransferFault::InsufficientSpace, "insufficient_space"),
        (TransferFault::MediaError, "media_error"),
        (TransferFault::DestinationLost, "destination_lost"),
    ] {
        let src_f = dir.path().join(format!("src-{expected_reason}.bin"));
        let dest_f = dir.path().join(format!("dest-{expected_reason}"));
        fs::create_dir_all(&dest_f).unwrap();
        write(&src_f, b"fault-payload");
        let mut request =
            TransferRequest::new(TransferKind::Copy, vec![src_f.clone()], dest_f.clone());
        request.options.fault = Some(fault);
        request.options.max_attempts = 3;
        let job = service.create_job(&auth, request, 1_980_001_210).unwrap();
        service.start_job(&auth, job.id(), 1_980_001_211).unwrap();
        let paused = wait(&service, &auth, job.id());
        assert_eq!(paused.state(), TransferJobState::Paused, "{fault:?}");
        assert_eq!(
            paused.record.reason.as_deref(),
            Some(expected_reason),
            "{fault:?}"
        );
        assert!(!dest_f.join(src_f.file_name().unwrap()).exists());
        service
            .set_fault_for_test(&auth, job.id(), None, 1_980_001_212)
            .unwrap();
        service.resume_job(&auth, job.id(), 1_980_001_213).unwrap();
        let done = wait(&service, &auth, job.id());
        assert_eq!(
            done.state(),
            TransferJobState::Completed,
            "{fault:?}: {:?}",
            done.grouped_exceptions()
        );
        assert_eq!(
            fs::read(dest_f.join(src_f.file_name().unwrap())).unwrap(),
            b"fault-payload"
        );
    }
}

#[test]
fn same_volume_and_cross_device_moves_preserve_incomplete_sources_and_report_cleanup() {
    let (dir, service, auth) = fixture();
    let src_dir = dir.path().join("move-src");
    let dest = dir.path().join("dest");
    fs::create_dir_all(src_dir.join("nested")).unwrap();
    fs::create_dir_all(&dest).unwrap();
    write(&src_dir.join("a.txt"), b"a");
    write(&src_dir.join("b.txt"), b"new-b");
    write(&src_dir.join("nested/b.txt"), b"b");
    let single = dir.path().join("single.txt");
    write(&single, b"single");
    let before_identity = ops::path_identity(&single).unwrap();
    let mut request = TransferRequest::new(TransferKind::Move, vec![single.clone()], dest.clone());
    request.options.max_attempts = 1;
    let job = service.create_job(&auth, request, 1_980_001_300).unwrap();
    service.start_job(&auth, job.id(), 1_980_001_301).unwrap();
    let done = wait(&service, &auth, job.id());
    assert_eq!(
        done.state(),
        TransferJobState::Completed,
        "{:?}",
        done.grouped_exceptions()
    );
    assert!(!single.exists());
    assert_eq!(
        ops::path_identity(&dest.join("single.txt")).unwrap(),
        before_identity
    );

    let skip_dest = dir.path().join("dest-skip");
    write(&skip_dest.join("move-src/b.txt"), b"existing");
    let mut request =
        TransferRequest::new(TransferKind::Move, vec![src_dir.clone()], skip_dest.clone());
    request.options.overwrite = OverwriteMode::Skip;
    request.options.max_attempts = 1;
    let job = service.create_job(&auth, request, 1_980_001_310).unwrap();
    service.start_job(&auth, job.id(), 1_980_001_311).unwrap();
    let partial = wait(&service, &auth, job.id());
    assert_eq!(partial.state(), TransferJobState::Partial);
    assert!(src_dir.join("a.txt").exists());
    assert!(
        src_dir.join("b.txt").exists(),
        "skipped child stays in source"
    );
    assert!(src_dir.join("nested/b.txt").exists());
    assert_eq!(fs::read(skip_dest.join("move-src/a.txt")).unwrap(), b"a");
    assert_eq!(
        fs::read(skip_dest.join("move-src/b.txt")).unwrap(),
        b"existing"
    );
    let failed = partial
        .items
        .iter()
        .find(|item| item.kind == "dir" && item.state == TransferItemState::Failed)
        .unwrap();
    assert_eq!(failed.error_code.as_deref(), Some("source_incomplete"));

    let cross_src = dir.path().join("cross.txt");
    write(&cross_src, b"cross");
    let cross_dest = dir.path().join("dest-cross");
    fs::create_dir_all(&cross_dest).unwrap();
    let mut request = TransferRequest::new(
        TransferKind::Move,
        vec![cross_src.clone()],
        cross_dest.clone(),
    );
    request.options.force_cross_device = true;
    request.options.fault = Some(TransferFault::FailSourceCleanup);
    request.options.max_attempts = 1;
    let job = service.create_job(&auth, request, 1_980_001_320).unwrap();
    service.start_job(&auth, job.id(), 1_980_001_321).unwrap();
    let partial = wait(&service, &auth, job.id());
    assert_eq!(partial.state(), TransferJobState::Partial);
    assert!(cross_src.exists());
    assert_eq!(fs::read(cross_dest.join("cross.txt")).unwrap(), b"cross");
    let message = partial
        .grouped_exceptions()
        .iter()
        .map(|group| group.message.clone())
        .collect::<Vec<_>>()
        .join(" ");
    assert!(message.contains("both copies"), "message: {message}");

    let grow_src = dir.path().join("grow-src");
    write(&grow_src.join("one.txt"), b"1");
    let grow_dest = dir.path().join("dest-grow");
    fs::create_dir_all(&grow_dest).unwrap();
    let mut request = TransferRequest::new(
        TransferKind::Move,
        vec![grow_src.clone()],
        grow_dest.clone(),
    );
    request.options.force_cross_device = true;
    request.options.fault = Some(TransferFault::AddSourceChildDuringMove);
    request.options.max_attempts = 1;
    let job = service.create_job(&auth, request, 1_980_001_330).unwrap();
    service.start_job(&auth, job.id(), 1_980_001_331).unwrap();
    let partial = wait(&service, &auth, job.id());
    assert_eq!(partial.state(), TransferJobState::Partial);
    assert!(grow_src.join("one.txt").exists());
    assert!(grow_dest.join("grow-src/one.txt").exists());
}

#[test]
fn pause_priority_rate_limit_and_background_delete_remain_available() {
    let (dir, service, auth) = fixture();
    let dest = dir.path().join("dest");
    fs::create_dir_all(&dest).unwrap();
    let mut ids = Vec::new();
    for (name, priority) in [("low", 1u8), ("high", 9u8), ("middle", 5u8)] {
        let src = dir.path().join(format!("{name}.txt"));
        write(&src, name.as_bytes());
        let mut request = TransferRequest::new(TransferKind::Copy, vec![src], dest.clone());
        request.options.priority = priority;
        request.options.rate_limit_bytes_per_sec = Some(512 * 1024);
        request.options.max_attempts = 1;
        let job = service.create_job(&auth, request, 1_980_001_400).unwrap();
        ids.push(job.id());
    }
    let order = service.priority_order().unwrap();
    assert_eq!(order[0], ids[1]);
    assert_eq!(order[1], ids[2]);
    assert_eq!(order[2], ids[0]);
    service
        .set_rate_limit(&auth, ids[1], Some(256 * 1024), 1_980_001_401)
        .unwrap();
    let job = service.get_job(&auth, ids[1]).unwrap().unwrap();
    assert_eq!(job.options().rate_limit_bytes_per_sec, Some(256 * 1024));
    service.pause_job(&auth, ids[0], 1_980_001_402).unwrap();
    assert_eq!(
        service.get_job(&auth, ids[0]).unwrap().unwrap().state(),
        TransferJobState::Paused
    );
    service.resume_job(&auth, ids[0], 1_980_001_403).unwrap();
    let done = wait(&service, &auth, ids[0]);
    assert_eq!(done.state(), TransferJobState::Completed);
    let src_rate = dir.path().join("rate.bin");
    write(&src_rate, &vec![3u8; 256 * 1024]);
    let rate_dest = dir.path().join("rate-dest");
    fs::create_dir_all(&rate_dest).unwrap();
    let mut request = TransferRequest::new(TransferKind::Copy, vec![src_rate], rate_dest.clone());
    request.options.rate_limit_bytes_per_sec = Some(512 * 1024);
    request.options.max_attempts = 1;
    let rate_job = service.create_job(&auth, request, 1_980_001_410).unwrap();
    let started = std::time::Instant::now();
    service
        .start_job(&auth, rate_job.id(), 1_980_001_411)
        .unwrap();
    let done = wait(&service, &auth, rate_job.id());
    assert_eq!(done.state(), TransferJobState::Completed);
    assert!(started.elapsed() >= std::time::Duration::from_millis(350));
    let tree = dir.path().join("delete-tree");
    write(&tree.join("a.txt"), b"a");
    let removed = ops::remove(&tree, &CancelToken::new()).unwrap();
    assert!(removed >= 2);
    assert!(!tree.exists());
}

#[test]
#[ignore = "manual disposable benchmark: writes large temporary trees under target/ and temp"]
fn benchmark_baseline_vs_queue_disposable() {
    use rc_core::ops::{TransferOptions, copy as ops_copy, volume_identity};
    let dir = tempfile::tempdir().unwrap();
    let bench_profile = dir.path().join("profile");
    fs::create_dir_all(&bench_profile).unwrap();
    let profile_id = crate::session_store::profile_identity(&bench_profile);
    let store = SqliteTaskStore::open_for_profile(
        bench_profile.join(crate::session_store::SESSION_DATABASE_FILE),
        &profile_id,
    )
    .unwrap();
    let service = FileTransferService::new(store, profile_id, Some(dir.path().join("orders")));
    let auth = RoutingAuthorization::owner();
    eprintln!(
        "BENCH root={} volume={:?} hardware_note=AMD_Ryzen_9_5950X_32_threads; OS page cache not dropped",
        dir.path().display(),
        volume_identity(dir.path())
    );
    // Large local file, 64 MiB.
    let src = dir.path().join("large.bin");
    fs::write(&src, vec![0x5Au8; 64 * 1024 * 1024]).unwrap();
    let base_dst = dir.path().join("baseline-large.bin");
    let baseline_start = std::time::Instant::now();
    let base_opts = TransferOptions::default();
    ops_copy(&src, &base_dst, &base_opts, &CancelToken::new(), None).unwrap();
    let baseline_elapsed = baseline_start.elapsed();
    let queue_dest = dir.path().join("queue-out");
    fs::create_dir_all(&queue_dest).unwrap();
    let mut request =
        TransferRequest::new(TransferKind::Copy, vec![src.clone()], queue_dest.clone());
    request.options.overwrite = OverwriteMode::Overwrite;
    request.options.max_attempts = 1;
    let job = service
        .create_job(&auth, request.clone(), 1_990_000_000)
        .unwrap();
    let started = std::time::Instant::now();
    service.start_job(&auth, job.id(), 1_990_000_001).unwrap();
    let queued = wait(&service, &auth, job.id());
    let dispatch_ms = started.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(
        queued.state(),
        TransferJobState::Completed,
        "{:?}",
        queued.grouped_exceptions()
    );
    let queue_elapsed = started.elapsed();
    assert!(queue_dest.join("large.bin").exists());
    let verify_dst = dir.path().join("verify");
    fs::create_dir_all(&verify_dst).unwrap();
    let mut request =
        TransferRequest::new(TransferKind::Copy, vec![src.clone()], verify_dst.clone());
    request.options.overwrite = OverwriteMode::Overwrite;
    request.options.verify = true;
    request.options.max_attempts = 1;
    let job = service.create_job(&auth, request, 1_990_000_010).unwrap();
    let verify_start = std::time::Instant::now();
    service.start_job(&auth, job.id(), 1_990_000_011).unwrap();
    let verified = wait(&service, &auth, job.id());
    let verify_elapsed = verify_start.elapsed();
    assert_eq!(verified.state(), TransferJobState::Completed);
    let mib = 64.0;
    eprintln!(
        "BENCH large_64MiB baseline_no_verify={:.3}s={:.1}MiB/s queue_no_verify={:.3}s={:.1}MiB/s dispatch_return={:.1}ms queue_verify_on={:.3}s={:.1}MiB/s retries=0",
        baseline_elapsed.as_secs_f64(),
        mib / baseline_elapsed.as_secs_f64(),
        queue_elapsed.as_secs_f64(),
        mib / queue_elapsed.as_secs_f64(),
        dispatch_ms,
        verify_elapsed.as_secs_f64(),
        mib / verify_elapsed.as_secs_f64()
    );
    let _ = base_dst;
    // Many small files: 1000 x 4 KiB.
    let small_src = dir.path().join("small-src");
    let small_base = dir.path().join("small-baseline");
    let small_queue = dir.path().join("small-queue");
    fs::create_dir_all(&small_src).unwrap();
    fs::create_dir_all(&small_base).unwrap();
    fs::create_dir_all(&small_queue).unwrap();
    for index in 0..1000 {
        fs::write(small_src.join(format!("f{index:04}.txt")), vec![b'x'; 4096]).unwrap();
    }
    let base_many_start = std::time::Instant::now();
    for index in 0..1000 {
        let name = format!("f{index:04}.txt");
        ops_copy(
            &small_src.join(&name),
            &small_base.join(&name),
            &base_opts,
            &CancelToken::new(),
            None,
        )
        .unwrap();
    }
    let base_many = base_many_start.elapsed();
    let request = TransferRequest::new(
        TransferKind::Copy,
        vec![small_src.clone()],
        small_queue.clone(),
    );
    let job = service.create_job(&auth, request, 1_990_000_020).unwrap();
    let many_start = std::time::Instant::now();
    service.start_job(&auth, job.id(), 1_990_000_021).unwrap();
    let many_done = wait(&service, &auth, job.id());
    let queue_many = many_start.elapsed();
    assert_eq!(
        many_done.state(),
        TransferJobState::Completed,
        "{:?}",
        many_done.grouped_exceptions()
    );
    assert_eq!(many_done.succeeded_items, 1001);
    assert_eq!(
        fs::read_dir(small_queue.join("small-src")).unwrap().count(),
        1000
    );
    eprintln!(
        "BENCH many_small_1000x4KiB baseline={:.3}s={:.0}files/s queue={:.3}s={:.0}files/s retries=0",
        base_many.as_secs_f64(),
        1000.0 / base_many.as_secs_f64(),
        queue_many.as_secs_f64(),
        1000.0 / queue_many.as_secs_f64()
    );
    // Cross-volume E: (workspace SSD) -> C: (profile SSD), 64 MiB, disposable under target/.
    let e_root = PathBuf::from("E:/Programming/RCommander/target/rcux-bench");
    if e_root.parent().is_some_and(|parent| parent.is_dir()) && dir.path().is_absolute() {
        let e_src = e_root.join("source");
        let _ = fs::remove_dir_all(&e_root);
        fs::create_dir_all(&e_src).unwrap();
        let e_file = e_src.join("cross.bin");
        fs::write(&e_file, vec![0xA5u8; 64 * 1024 * 1024]).unwrap();
        let cross_dest = dir.path().join("cross-dest");
        fs::create_dir_all(&cross_dest).unwrap();
        let mut request =
            TransferRequest::new(TransferKind::Copy, vec![e_file], cross_dest.clone());
        request.options.overwrite = OverwriteMode::Overwrite;
        request.options.max_attempts = 1;
        let job = service.create_job(&auth, request, 1_990_000_030).unwrap();
        let cross_start = std::time::Instant::now();
        service.start_job(&auth, job.id(), 1_990_000_031).unwrap();
        let cross_done = wait(&service, &auth, job.id());
        let cross_elapsed = cross_start.elapsed();
        assert_eq!(cross_done.state(), TransferJobState::Completed);
        eprintln!(
            "BENCH cross_device_E_to_C_64MiB queue={:.3}s={:.1}MiB/s retries=0",
            cross_elapsed.as_secs_f64(),
            64.0 / cross_elapsed.as_secs_f64()
        );
        let _ = fs::remove_dir_all(&e_root);
    } else {
        eprintln!("BENCH cross_device unavailable: workspace target directory not present");
    }
}

#[test]
fn partial_directory_enumeration_is_reported_and_replanned_on_retry() {
    let (dir, service, auth) = fixture();
    let src = dir.path().join("enum-src");
    let dest = dir.path().join("enum-dest");
    fs::create_dir_all(src.join("nested")).unwrap();
    fs::create_dir_all(&dest).unwrap();
    write(&src.join("healthy.txt"), b"healthy");
    write(&src.join("nested/child-a.txt"), b"a");
    write(&src.join("nested/child-b.txt"), b"b");
    let job_id = copy_job(&service, &auth, vec![src.clone()], &dest, |options| {
        options.max_attempts = 1;
        options.retry_backoff_ms = 0;
        options.fault = Some(TransferFault::DirectoryReadError);
    });
    let partial = wait(&service, &auth, job_id);
    assert_eq!(partial.state(), TransferJobState::Partial);
    assert_eq!(
        fs::read(dest.join("enum-src/healthy.txt")).unwrap(),
        b"healthy"
    );
    assert!(!dest.join("enum-src/nested/child-a.txt").exists());
    let codes: Vec<String> = partial
        .grouped_exceptions()
        .iter()
        .map(|group| group.error_code.clone())
        .collect();
    assert!(
        codes.iter().any(|code| code == "directory_read_error"),
        "codes={codes:?}"
    );
    service
        .bulk_action(
            &auth,
            job_id,
            TransferBulkAction::RetryFailed,
            1_980_002_000,
        )
        .unwrap();
    service.resume_job(&auth, job_id, 1_980_002_001).unwrap();
    let still_partial = wait(&service, &auth, job_id);
    assert_eq!(still_partial.state(), TransferJobState::Partial);
    assert!(!dest.join("enum-src/nested/child-a.txt").exists());
    service
        .set_fault_for_test(&auth, job_id, None, 1_980_002_002)
        .unwrap();
    service
        .bulk_action(
            &auth,
            job_id,
            TransferBulkAction::RetryFailed,
            1_980_002_003,
        )
        .unwrap();
    service.resume_job(&auth, job_id, 1_980_002_004).unwrap();
    let done = wait(&service, &auth, job_id);
    assert_eq!(
        done.state(),
        TransferJobState::Completed,
        "{:?}",
        done.grouped_exceptions()
    );
    assert_eq!(
        fs::read(dest.join("enum-src/nested/child-a.txt")).unwrap(),
        b"a"
    );
    assert_eq!(
        fs::read(dest.join("enum-src/nested/child-b.txt")).unwrap(),
        b"b"
    );
    assert_eq!(
        fs::read(dest.join("enum-src/healthy.txt")).unwrap(),
        b"healthy"
    );
}

#[test]
fn concurrent_resume_from_two_service_instances_claims_once() {
    let (dir, service, auth) = fixture();
    let src = dir.path().join("src.bin");
    let dest = dir.path().join("dest");
    fs::create_dir_all(&dest).unwrap();
    write(&src, &vec![9u8; 200_000]);
    let mut request = TransferRequest::new(TransferKind::Copy, vec![src.clone()], dest.clone());
    request.options.rate_limit_bytes_per_sec = Some(256 * 1024);
    request.options.max_attempts = 1;
    let job = service.create_job(&auth, request, 1_980_003_000).unwrap();
    service.pause_job(&auth, job.id(), 1_980_003_001).unwrap();
    let profile_path = dir.path().join("profile");
    let profile_id = crate::session_store::profile_identity(&profile_path);
    let store2 = SqliteTaskStore::open_for_profile(
        profile_path.join(crate::session_store::SESSION_DATABASE_FILE),
        &profile_id,
    )
    .unwrap();
    let service2 = FileTransferService::new(store2, profile_id, Some(dir.path().join("orders")));
    let job_id = job.id();
    let barrier = Arc::new(std::sync::Barrier::new(3));
    let mut handles = Vec::new();
    for (service, now) in [(service.clone(), 1_980_003_010), (service2, 1_980_003_011)] {
        let barrier = barrier.clone();
        handles.push(std::thread::spawn(move || {
            let auth = RoutingAuthorization::owner();
            barrier.wait();
            service.resume_job(&auth, job_id, now).map(|_| ())
        }));
    }
    barrier.wait();
    let mut ok = 0;
    let mut errors = Vec::new();
    for handle in handles {
        match handle.join().unwrap() {
            Ok(()) => ok += 1,
            Err(error) => errors.push(error.code().to_string()),
        }
    }
    assert_eq!(
        ok, 1,
        "exactly one resume claims the job; errors={errors:?}"
    );
    assert_eq!(errors.len(), 1);
    assert!(
        errors[0] == "transfer_state_changed" || errors[0] == "transfer_state_invalid",
        "unexpected error: {errors:?}"
    );
    let done = wait(&service, &auth, job.id());
    assert_eq!(
        done.state(),
        TransferJobState::Completed,
        "{:?}",
        done.grouped_exceptions()
    );
    assert_eq!(fs::read(dest.join("src.bin")).unwrap(), vec![9u8; 200_000]);
    assert_no_temp_files(&dest);
}

fn reopen_service(dir: &tempfile::TempDir) -> FileTransferService {
    let profile = dir.path().join("profile");
    fs::create_dir_all(&profile).unwrap();
    let profile_id = crate::session_store::profile_identity(&profile);
    let store = SqliteTaskStore::open_for_profile(
        profile.join(crate::session_store::SESSION_DATABASE_FILE),
        &profile_id,
    )
    .unwrap();
    FileTransferService::new(store, profile_id, Some(dir.path().join("orders")))
}

fn clear_hook() {
    rc_core::ops::set_publication_hook_for_test(None);
}

static HOOK_TEST_LOCK: Mutex<()> = Mutex::new(());

fn hook_test_lock() -> std::sync::MutexGuard<'static, ()> {
    HOOK_TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner())
}

#[test]
fn interrupt_after_backup_restores_original_before_resume_and_resume_twice_is_idempotent() {
    let (dir, service, auth) = fixture();
    let src = dir.path().join("src.txt");
    let dest = dir.path().join("dest");
    fs::create_dir_all(&dest).unwrap();
    write(&src, b"NEW-CONTENT");
    write(&dest.join("src.txt"), b"ORIGINAL-DEST");
    let mut request = TransferRequest::new(TransferKind::Copy, vec![src.clone()], dest.clone());
    request.options.overwrite = OverwriteMode::Overwrite;
    request.options.max_attempts = 1;
    request.options.fault = Some(TransferFault::InterruptAfterBackup);
    let job = service.create_job(&auth, request, 1_981_000_000).unwrap();
    let id = job.id();
    service.start_job(&auth, id, 1_981_000_001).unwrap();
    let crashed = wait(&service, &auth, id);
    let backup = crashed.items[0].backup_path.clone().unwrap();
    assert_eq!(
        crashed.state(),
        TransferJobState::Running,
        "simulated crash leaves persisted running state"
    );
    assert!(!dest.join("src.txt").exists());
    assert_eq!(fs::read(&backup).unwrap(), b"ORIGINAL-DEST");
    let stage = crashed.items[0].stage_path.clone().unwrap();
    assert_eq!(fs::read(&stage).unwrap(), b"NEW-CONTENT");
    assert_eq!(crashed.items[0].recovery_phase, "publishing");
    // Reopen the persisted profile: recovery must restore the previous destination before
    // cleaning either temporary path.
    let service2 = reopen_service(&dir);
    let auth2 = RoutingAuthorization::owner();
    let recovered = service2.reconcile_startup(1_981_000_010).unwrap();
    assert!(!recovered.is_empty());
    let paused = service2.get_job(&auth2, id).unwrap().unwrap();
    assert_eq!(paused.state(), TransferJobState::Paused);
    assert_eq!(paused.record.reason.as_deref(), Some("interrupted"));
    assert_eq!(fs::read(dest.join("src.txt")).unwrap(), b"ORIGINAL-DEST");
    assert!(
        !backup.exists(),
        "proven backup was restored and moved back"
    );
    assert!(!stage.exists(), "job-owned stage was cleaned after restore");
    let item_after = &paused.items[0];
    assert_eq!(item_after.state, TransferItemState::Queued);
    assert_eq!(item_after.recovery_phase, "none");
    assert!(item_after.backup_path.is_none());
    service2
        .set_fault_for_test(&auth2, id, None, 1_981_000_011)
        .unwrap();
    service2.resume_job(&auth2, id, 1_981_000_012).unwrap();
    let done = wait(&service2, &auth2, id);
    assert_eq!(
        done.state(),
        TransferJobState::Completed,
        "{:?}",
        done.grouped_exceptions()
    );
    assert_eq!(fs::read(dest.join("src.txt")).unwrap(), b"NEW-CONTENT");
    assert_eq!(fs::read(&src).unwrap(), b"NEW-CONTENT");
    // Second resume cannot duplicate work.
    assert_eq!(
        service2
            .resume_job(&auth2, id, 1_981_000_013)
            .unwrap_err()
            .code(),
        "transfer_state_invalid"
    );
    assert_eq!(fs::read(dest.join("src.txt")).unwrap(), b"NEW-CONTENT");
    assert_no_temp_files(&dest);
}

#[test]
fn failed_publication_followed_by_failed_rollback_preserves_backup_and_reports_it() {
    let (dir, service, auth) = fixture();
    let src = dir.path().join("src.txt");
    let dest = dir.path().join("dest");
    fs::create_dir_all(&dest).unwrap();
    write(&src, b"NEW");
    write(&dest.join("src.txt"), b"ORIGINAL");
    let mut request = TransferRequest::new(TransferKind::Copy, vec![src.clone()], dest.clone());
    request.options.overwrite = OverwriteMode::Overwrite;
    request.options.max_attempts = 1;
    request.options.fault = Some(TransferFault::FailStageRenameAndRollback);
    let job = service.create_job(&auth, request, 1_981_000_100).unwrap();
    let id = job.id();
    service.start_job(&auth, id, 1_981_000_101).unwrap();
    let partial = wait(&service, &auth, id);
    let backup = partial.items[0].backup_path.clone().unwrap();
    assert_eq!(partial.state(), TransferJobState::Partial);
    let failed = &partial.items[0];
    assert_eq!(failed.state, TransferItemState::Failed);
    assert_eq!(
        failed.error_code.as_deref(),
        Some("publication_rollback_failed")
    );
    assert!(!dest.join("src.txt").exists());
    assert_eq!(fs::read(&backup).unwrap(), b"ORIGINAL");
    let message = failed.error_message.as_deref().unwrap_or_default();
    assert!(message.contains("rollback failed"), "{message}");
    assert!(message.contains(&backup.display().to_string()), "{message}");
    assert_eq!(fs::read(&src).unwrap(), b"NEW");
    // Reopen the profile: the failed rollback is reconciled from persisted evidence.
    let service2 = reopen_service(&dir);
    let auth2 = RoutingAuthorization::owner();
    service2.reconcile_startup(1_981_000_110).unwrap();
    let after = service2.get_job(&auth2, id).unwrap().unwrap();
    assert_eq!(fs::read(dest.join("src.txt")).unwrap(), b"ORIGINAL");
    assert!(!backup.exists());
    assert_eq!(after.items[0].state, TransferItemState::Queued);
    service2
        .set_fault_for_test(&auth2, id, None, 1_981_000_111)
        .unwrap();
    service2.resume_job(&auth2, id, 1_981_000_112).unwrap();
    let done = wait(&service2, &auth2, id);
    assert_eq!(
        done.state(),
        TransferJobState::Completed,
        "{:?}",
        done.grouped_exceptions()
    );
    assert_eq!(fs::read(dest.join("src.txt")).unwrap(), b"NEW");
}

#[test]
fn new_destination_created_during_recovery_is_preserved_with_original_backup() {
    let (dir, service, auth) = fixture();
    let src = dir.path().join("src.txt");
    let dest = dir.path().join("dest");
    fs::create_dir_all(&dest).unwrap();
    write(&src, b"NEW");
    write(&dest.join("src.txt"), b"ORIGINAL");
    let mut request = TransferRequest::new(TransferKind::Copy, vec![src.clone()], dest.clone());
    request.options.overwrite = OverwriteMode::Overwrite;
    request.options.max_attempts = 1;
    request.options.fault = Some(TransferFault::InterruptAfterBackup);
    let job = service.create_job(&auth, request, 1_981_000_200).unwrap();
    let id = job.id();
    service.start_job(&auth, id, 1_981_000_201).unwrap();
    let crashed = wait(&service, &auth, id);
    let backup = crashed.items[0].backup_path.clone().unwrap();
    // Another application creates a new destination while the original is in our backup.
    write(&dest.join("src.txt"), b"COMPETING-WRITER");
    let service2 = reopen_service(&dir);
    let auth2 = RoutingAuthorization::owner();
    service2.reconcile_startup(1_981_000_210).unwrap();
    let paused = service2.get_job(&auth2, id).unwrap().unwrap();
    assert_eq!(fs::read(dest.join("src.txt")).unwrap(), b"COMPETING-WRITER");
    assert_eq!(fs::read(&backup).unwrap(), b"ORIGINAL");
    let failed = &paused.items[0];
    assert_eq!(failed.state, TransferItemState::Failed);
    assert_eq!(failed.error_code.as_deref(), Some("recovery_conflict"));
    let message = failed.error_message.as_deref().unwrap_or_default();
    assert!(message.contains(&dest.display().to_string()), "{message}");
    assert!(message.contains(&backup.display().to_string()), "{message}");
    assert_eq!(fs::read(&src).unwrap(), b"NEW");
    // Resume does not overwrite either copy or delete the evidence.
    service2.resume_job(&auth2, id, 1_981_000_211).unwrap();
    let after_resume = wait(&service2, &auth2, id);
    assert_eq!(fs::read(dest.join("src.txt")).unwrap(), b"COMPETING-WRITER");
    assert_eq!(fs::read(&backup).unwrap(), b"ORIGINAL");
    assert_ne!(after_resume.state(), TransferJobState::Completed);
}

#[test]
fn pre_existing_unrelated_files_at_temporary_paths_are_preserved() {
    // Stage path conflict.
    let (dir, service, auth) = fixture();
    let src = dir.path().join("stage-src.txt");
    let dest = dir.path().join("stage-dest");
    fs::create_dir_all(&dest).unwrap();
    write(&src, b"NEW");
    let request = TransferRequest::new(TransferKind::Copy, vec![src.clone()], dest.clone());
    let job = service.create_job(&auth, request, 1_981_000_300).unwrap();
    let stage = stage_path_for(&job.items[0], "tmp");
    write(&stage, b"UNRELATED-STAGE");
    service.start_job(&auth, job.id(), 1_981_000_301).unwrap();
    let partial = wait(&service, &auth, job.id());
    assert_eq!(partial.state(), TransferJobState::Partial);
    assert_eq!(
        partial.items[0].error_code.as_deref(),
        Some("temp_path_conflict")
    );
    assert_eq!(fs::read(&stage).unwrap(), b"UNRELATED-STAGE");
    assert!(!dest.join("stage-src.txt").exists());
    assert_eq!(fs::read(&src).unwrap(), b"NEW");

    // Backup path conflict.
    let src2 = dir.path().join("bak-src.txt");
    let dest2 = dir.path().join("bak-dest");
    fs::create_dir_all(&dest2).unwrap();
    write(&src2, b"NEW2");
    write(&dest2.join("bak-src.txt"), b"ORIGINAL2");
    let mut request = TransferRequest::new(TransferKind::Copy, vec![src2.clone()], dest2.clone());
    request.options.overwrite = OverwriteMode::Overwrite;
    let job2 = service.create_job(&auth, request, 1_981_000_310).unwrap();
    let backup = stage_path_for(&job2.items[0], "bak");
    write(&backup, b"UNRELATED-BACKUP");
    service.start_job(&auth, job2.id(), 1_981_000_311).unwrap();
    let partial2 = wait(&service, &auth, job2.id());
    assert_eq!(partial2.state(), TransferJobState::Partial);
    assert_eq!(
        partial2.items[0].error_code.as_deref(),
        Some("temp_path_conflict")
    );
    assert_eq!(fs::read(dest2.join("bak-src.txt")).unwrap(), b"ORIGINAL2");
    assert_eq!(fs::read(&backup).unwrap(), b"UNRELATED-BACKUP");
    assert_eq!(fs::read(&src2).unwrap(), b"NEW2");
    let stage2 = stage_path_for(&job2.items[0], "tmp");
    assert!(
        !stage2.exists(),
        "owned staging file cleaned; unrelated backup file preserved"
    );
}

#[test]
fn same_volume_move_backup_boundary_and_competing_destination_are_recoverable() {
    let (dir, service, auth) = fixture();
    let src = dir.path().join("move-src.txt");
    let dest = dir.path().join("dest");
    fs::create_dir_all(&dest).unwrap();
    write(&src, b"MOVED-NEW");
    write(&dest.join("move-src.txt"), b"ORIGINAL");
    let mut request = TransferRequest::new(TransferKind::Move, vec![src.clone()], dest.clone());
    request.options.overwrite = OverwriteMode::Overwrite;
    request.options.max_attempts = 1;
    request.options.fault = Some(TransferFault::InterruptAfterBackup);
    let job = service.create_job(&auth, request, 1_981_000_400).unwrap();
    let id = job.id();
    service.start_job(&auth, id, 1_981_000_401).unwrap();
    let crashed = wait(&service, &auth, id);
    let backup = crashed.items[0].backup_path.clone().unwrap();
    assert_eq!(crashed.state(), TransferJobState::Running);
    assert!(src.exists());
    assert!(!dest.join("move-src.txt").exists());
    assert_eq!(fs::read(&backup).unwrap(), b"ORIGINAL");
    let service2 = reopen_service(&dir);
    let auth2 = RoutingAuthorization::owner();
    service2.reconcile_startup(1_981_000_410).unwrap();
    assert_eq!(fs::read(dest.join("move-src.txt")).unwrap(), b"ORIGINAL");
    assert!(!backup.exists());
    assert_eq!(fs::read(&src).unwrap(), b"MOVED-NEW");
    service2
        .set_fault_for_test(&auth2, id, None, 1_981_000_411)
        .unwrap();
    service2.resume_job(&auth2, id, 1_981_000_412).unwrap();
    let done = wait(&service2, &auth2, id);
    assert_eq!(
        done.state(),
        TransferJobState::Completed,
        "{:?}",
        done.grouped_exceptions()
    );
    assert!(!src.exists());
    assert_eq!(fs::read(dest.join("move-src.txt")).unwrap(), b"MOVED-NEW");
    assert_eq!(
        service2
            .resume_job(&auth2, id, 1_981_000_413)
            .unwrap_err()
            .code(),
        "transfer_state_invalid"
    );
    // Competing destination during recovery keeps source, backup and competitor.
    let src2 = dir.path().join("move-src2.txt");
    write(&src2, b"NEW2");
    write(&dest.join("move-src2.txt"), b"OLD2");
    let mut request = TransferRequest::new(TransferKind::Move, vec![src2.clone()], dest.clone());
    request.options.overwrite = OverwriteMode::Overwrite;
    request.options.max_attempts = 1;
    request.options.fault = Some(TransferFault::InterruptAfterBackup);
    let job2 = service2.create_job(&auth2, request, 1_981_000_420).unwrap();
    service2
        .start_job(&auth2, job2.id(), 1_981_000_421)
        .unwrap();
    let crashed2 = wait(&service2, &auth2, job2.id());
    let backup2 = crashed2.items[0].backup_path.clone().unwrap();
    write(&dest.join("move-src2.txt"), b"COMPETING2");
    let service3 = reopen_service(&dir);
    let auth3 = RoutingAuthorization::owner();
    service3.reconcile_startup(1_981_000_430).unwrap();
    let after = service3.get_job(&auth3, job2.id()).unwrap().unwrap();
    assert_eq!(
        after.items[0].error_code.as_deref(),
        Some("recovery_conflict")
    );
    assert_eq!(fs::read(dest.join("move-src2.txt")).unwrap(), b"COMPETING2");
    assert_eq!(fs::read(&backup2).unwrap(), b"OLD2");
    assert_eq!(fs::read(&src2).unwrap(), b"NEW2");
}

#[test]
fn opposite_publication_boundary_does_not_replay_append_or_replace_for_v21_or_v20() {
    for append in [true, false] {
        let (dir, service, auth) = fixture();
        let src = dir.path().join("src.txt");
        let dest = dir.path().join("dest");
        fs::create_dir_all(&dest).unwrap();
        write(&src, b"NEW");
        write(&dest.join("src.txt"), b"ORIG");
        let mut request = TransferRequest::new(TransferKind::Copy, vec![src.clone()], dest.clone());
        request.options.overwrite = if append {
            OverwriteMode::Append
        } else {
            OverwriteMode::Overwrite
        };
        request.options.max_attempts = 1;
        request.options.fault = Some(TransferFault::InterruptAfterStageRename);
        let job = service.create_job(&auth, request, 1_981_000_500).unwrap();
        let id = job.id();
        service.start_job(&auth, id, 1_981_000_501).unwrap();
        let crashed = wait(&service, &auth, id);
        let backup = crashed.items[0].backup_path.clone().unwrap();
        assert_eq!(crashed.state(), TransferJobState::Running);
        let expected = if append {
            b"ORIGNEW".as_slice()
        } else {
            b"NEW".as_slice()
        };
        assert_eq!(fs::read(dest.join("src.txt")).unwrap(), expected);
        assert_eq!(fs::read(&backup).unwrap(), b"ORIG");
        assert_eq!(crashed.items[0].recovery_phase, "publishing");
        // Simulate the same persisted shape from a v20 item (no phase/identity columns).
        if append {
            service
                .store()
                .database()
                .write(|tx| {
                    tx.execute(
                        "UPDATE file_transfer_items SET recovery_phase = 'none', stage_identity = NULL, published_snapshot = NULL WHERE job_id = ?1",
                        [id as i64],
                    )
                    .map_err(map_sql_error)?;
                    Ok(())
                })
                .unwrap();
        }
        let service2 = reopen_service(&dir);
        let auth2 = RoutingAuthorization::owner();
        service2.reconcile_startup(1_981_000_510).unwrap();
        let paused = service2.get_job(&auth2, id).unwrap().unwrap();
        assert_eq!(
            paused.items[0].state,
            TransferItemState::Succeeded,
            "append={append}"
        );
        assert_eq!(fs::read(dest.join("src.txt")).unwrap(), expected);
        assert!(
            !backup.exists(),
            "proven backup removed only after confirmed publication"
        );
        service2.resume_job(&auth2, id, 1_981_000_511).unwrap();
        let done = wait(&service2, &auth2, id);
        assert_eq!(done.state(), TransferJobState::Completed, "append={append}");
        assert_eq!(fs::read(dest.join("src.txt")).unwrap(), expected);
        assert_eq!(
            service2
                .resume_job(&auth2, id, 1_981_000_512)
                .unwrap_err()
                .code(),
            "transfer_state_invalid"
        );
        assert_eq!(fs::read(dest.join("src.txt")).unwrap(), expected);
    }
}

#[test]
fn legacy_v20_pre_rename_publication_intent_never_deletes_equal_destination_source() {
    let (dir, service, auth) = fixture();
    let src = dir.path().join("same.txt");
    let dest = dir.path().join("dest");
    fs::create_dir_all(&dest).unwrap();
    write(&src, b"EQUAL-BYTES");
    write(&dest.join("same.txt"), b"EQUAL-BYTES");
    let mut request = TransferRequest::new(TransferKind::Move, vec![src.clone()], dest.clone());
    request.options.overwrite = OverwriteMode::Overwrite;
    let job = service.create_job(&auth, request, 1_981_000_600).unwrap();
    let record = service.load_record(job.id()).unwrap().unwrap();
    let mut item = job.items[0].clone();
    item.state = TransferItemState::Published;
    item.recovery_phase = "none".into();
    item.published = true;
    item.stage_identity = None;
    item.published_snapshot = None;
    recover_item_state(&record, &mut item, 1_981_000_601);
    assert_eq!(item.state, TransferItemState::Failed);
    assert_eq!(item.error_code.as_deref(), Some("recovery_uncertain"));
    assert!(
        src.exists(),
        "equal destination bytes never justify deleting a source"
    );
    assert_eq!(fs::read(&src).unwrap(), b"EQUAL-BYTES");
    assert_eq!(fs::read(dest.join("same.txt")).unwrap(), b"EQUAL-BYTES");
}

#[test]
fn destination_changed_while_staging_or_before_publication_preserves_competitor() {
    let _hook_guard = hook_test_lock();
    for (label, point, append) in [
        ("col-stage", PublicationPoint::StagingComplete, false),
        ("col-before", PublicationPoint::BeforeStageRename, false),
        ("col-append", PublicationPoint::StagingComplete, true),
    ] {
        let (dir, service, auth) = fixture();
        let src = dir.path().join(format!("{label}.txt"));
        let dest = dir.path().join(format!("{label}-dest"));
        fs::create_dir_all(&dest).unwrap();
        write(&src, b"NEW-DATA");
        let target = dest.join(format!("{label}.txt"));
        write(&target, b"ORIGINAL-DATA");
        let mut request = TransferRequest::new(TransferKind::Copy, vec![src.clone()], dest.clone());
        request.options.overwrite = if append {
            OverwriteMode::Append
        } else {
            OverwriteMode::Overwrite
        };
        request.options.max_attempts = 1;
        let job = service.create_job(&auth, request, 1_981_100_000).unwrap();
        let backup_path = stage_path_for(&job.items[0], "bak");
        let target_for_hook = target.clone();
        let point_for_hook = point;
        rc_core::ops::set_publication_hook_for_test(Some(Arc::new(move |p, path| {
            if p == point_for_hook && path == target_for_hook {
                let _ = fs::write(path, b"COMPETING-WRITER");
            }
        })));
        service.start_job(&auth, job.id(), 1_981_100_001).unwrap();
        let partial = wait(&service, &auth, job.id());
        clear_hook();
        let item = &partial.items[0];
        assert_eq!(item.state, TransferItemState::Failed, "{label}");
        assert_eq!(
            item.error_code.as_deref(),
            Some("target_changed"),
            "{label}"
        );
        assert_eq!(fs::read(&target).unwrap(), b"COMPETING-WRITER", "{label}");
        assert_eq!(fs::read(&src).unwrap(), b"NEW-DATA", "{label}");
        if point == PublicationPoint::BeforeStageRename {
            assert_eq!(fs::read(&backup_path).unwrap(), b"ORIGINAL-DATA", "{label}");
            let message = item.error_message.as_deref().unwrap_or_default();
            assert!(
                message.contains(&backup_path.display().to_string()),
                "{label}: {message}"
            );
        } else {
            assert_eq!(fs::read(&target).unwrap(), b"COMPETING-WRITER", "{label}");
            assert!(!backup_path.exists(), "{label}");
        }
        let stage = stage_path_for(item, "tmp");
        assert!(!stage.exists(), "{label}: owned stage cleaned");
    }
}

#[test]
fn rename_collision_after_planning_does_not_overwrite_new_target() {
    let _hook_guard = hook_test_lock();
    let (dir, service, auth) = fixture();
    let src = dir.path().join("rename-src.txt");
    let dest = dir.path().join("rename-dest");
    fs::create_dir_all(&dest).unwrap();
    write(&src, b"SOURCE-RENAME");
    write(&dest.join("rename-src.txt"), b"EXISTING");
    let mut request = TransferRequest::new(TransferKind::Move, vec![src.clone()], dest.clone());
    request.options.overwrite = OverwriteMode::Rename;
    request.options.max_attempts = 1;
    let job = service.create_job(&auth, request, 1_981_100_100).unwrap();
    let planned_target = job.items[0].target_path.clone();
    assert_ne!(planned_target, dest.join("rename-src.txt"));
    let hooked_target = planned_target.clone();
    rc_core::ops::set_publication_hook_for_test(Some(Arc::new(move |point, path| {
        if point == PublicationPoint::BeforeStageRename && path == hooked_target {
            let _ = fs::write(path, b"RENAMED-COMPETITOR");
        }
    })));
    service.start_job(&auth, job.id(), 1_981_100_101).unwrap();
    let partial = wait(&service, &auth, job.id());
    clear_hook();
    assert_eq!(fs::read(&planned_target).unwrap(), b"RENAMED-COMPETITOR");
    assert_eq!(fs::read(&src).unwrap(), b"SOURCE-RENAME");
    assert_eq!(fs::read(dest.join("rename-src.txt")).unwrap(), b"EXISTING");
    assert_eq!(partial.items[0].state, TransferItemState::Failed);
    assert_eq!(
        partial.items[0].error_code.as_deref(),
        Some("target_changed")
    );
}

#[test]
fn hard_link_unavailable_fallback_publishes_create_and_preserves_unrelated_target() {
    let _hook_guard = hook_test_lock();
    // Successful conservative fallback with exclusive create.
    let (dir, service, auth) = fixture();
    let src = dir.path().join("fallback-src.txt");
    let dest = dir.path().join("fallback-dest");
    fs::create_dir_all(&dest).unwrap();
    write(&src, b"FALLBACK-DATA");
    let mut request = TransferRequest::new(TransferKind::Copy, vec![src.clone()], dest.clone());
    request.options.max_attempts = 1;
    request.options.fault = Some(TransferFault::DisableHardLink);
    let job = service.create_job(&auth, request, 1_981_100_200).unwrap();
    service.start_job(&auth, job.id(), 1_981_100_201).unwrap();
    let done = wait(&service, &auth, job.id());
    assert_eq!(
        done.state(),
        TransferJobState::Completed,
        "{:?}",
        done.grouped_exceptions()
    );
    assert_eq!(
        fs::read(dest.join("fallback-src.txt")).unwrap(),
        b"FALLBACK-DATA"
    );
    assert_eq!(fs::read(&src).unwrap(), b"FALLBACK-DATA");
    assert!(!stage_path_for(&done.items[0], "tmp").exists());

    // Competing writer creates the target immediately before fallback publication.
    let src2 = dir.path().join("fallback2-src.txt");
    let target2 = dest.join("fallback2-src.txt");
    write(&src2, b"FALLBACK-NEW");
    let mut request = TransferRequest::new(TransferKind::Copy, vec![src2.clone()], dest.clone());
    request.options.max_attempts = 1;
    request.options.fault = Some(TransferFault::DisableHardLink);
    let job2 = service.create_job(&auth, request, 1_981_100_210).unwrap();
    let hooked_target = target2.clone();
    rc_core::ops::set_publication_hook_for_test(Some(Arc::new(move |point, path| {
        if point == PublicationPoint::StagingComplete && path == hooked_target {
            let _ = fs::write(path, b"EXISTING-UNRELATED");
        }
    })));
    service.start_job(&auth, job2.id(), 1_981_100_211).unwrap();
    let partial = wait(&service, &auth, job2.id());
    clear_hook();
    assert_eq!(fs::read(&target2).unwrap(), b"EXISTING-UNRELATED");
    assert_eq!(fs::read(&src2).unwrap(), b"FALLBACK-NEW");
    assert_eq!(partial.items[0].state, TransferItemState::Failed);
    assert!(matches!(
        partial.items[0].error_code.as_deref(),
        Some("destination_exists") | Some("collision_changed")
    ));
    assert!(!stage_path_for(&partial.items[0], "tmp").exists());
}

#[test]
fn competing_workers_to_same_new_destination_preserve_winner() {
    let (dir, service, auth) = fixture();
    let dest = dir.path().join("two-workers-dest");
    fs::create_dir_all(&dest).unwrap();
    let src_a = dir.path().join("worker-a.txt");
    let src_b = dir.path().join("worker-b.txt");
    write(&src_a, b"A".repeat(64 * 1024).as_slice());
    write(&src_b, b"B".repeat(64 * 1024).as_slice());
    let request_a = TransferRequest::new(TransferKind::Copy, vec![src_a.clone()], dest.clone());
    let request_b = TransferRequest::new(TransferKind::Copy, vec![src_b.clone()], dest.clone());
    let job_a = service.create_job(&auth, request_a, 1_981_100_300).unwrap();
    let job_b = service.create_job(&auth, request_b, 1_981_100_301).unwrap();
    service.start_job(&auth, job_a.id(), 1_981_100_302).unwrap();
    service.start_job(&auth, job_b.id(), 1_981_100_303).unwrap();
    let done_a = wait(&service, &auth, job_a.id());
    let done_b = wait(&service, &auth, job_b.id());
    let mut completed = 0;
    for (done, src) in [(&done_a, &src_a), (&done_b, &src_b)] {
        if done.state() == TransferJobState::Completed {
            completed += 1;
            let dest_file = dest.join(src.file_name().unwrap());
            assert_eq!(fs::read(&dest_file).unwrap(), fs::read(src).unwrap());
        } else {
            assert_eq!(done.items[0].state, TransferItemState::Failed);
        }
    }
    // Both targets are distinct names unless the sources share a name; use same name case below.
    assert_eq!(completed, 2);
    // Same destination file name from competing workers: exactly one wins.
    let src_c = dir.path().join("shared.txt");
    let src_d = dir.path().join("shared.txt");
    let sub_c = dir.path().join("c");
    let sub_d = dir.path().join("d");
    fs::create_dir_all(&sub_c).unwrap();
    fs::create_dir_all(&sub_d).unwrap();
    let file_c = sub_c.join("shared.txt");
    let file_d = sub_d.join("shared.txt");
    write(&file_c, b"CONTENT-C");
    write(&file_d, b"CONTENT-D");
    let dest_two = dir.path().join("shared-dest");
    fs::create_dir_all(&dest_two).unwrap();
    let job_c = service
        .create_job(
            &auth,
            TransferRequest::new(TransferKind::Copy, vec![file_c.clone()], dest_two.clone()),
            1_981_100_310,
        )
        .unwrap();
    let job_d = service
        .create_job(
            &auth,
            TransferRequest::new(TransferKind::Copy, vec![file_d.clone()], dest_two.clone()),
            1_981_100_311,
        )
        .unwrap();
    service.start_job(&auth, job_c.id(), 1_981_100_312).unwrap();
    service.start_job(&auth, job_d.id(), 1_981_100_313).unwrap();
    let done_c = wait(&service, &auth, job_c.id());
    let done_d = wait(&service, &auth, job_d.id());
    let final_bytes = fs::read(dest_two.join("shared.txt")).unwrap();
    assert!(final_bytes == b"CONTENT-C" || final_bytes == b"CONTENT-D");
    let winners = [&done_c, &done_d]
        .iter()
        .filter(|job| job.state() == TransferJobState::Completed)
        .count();
    assert_eq!(winners, 1, "exactly one competing worker publishes");
    let _ = (src_c, src_d);
}

fn dir_move_fixture(
    dir: &tempfile::TempDir,
) -> (PathBuf, PathBuf, FileTransferService, RoutingAuthorization) {
    let source_root = dir.path().join("tree-src");
    let dest = dir.path().join("tree-dest");
    fs::create_dir_all(source_root.join("nested").join("sub")).unwrap();
    fs::create_dir_all(&dest).unwrap();
    write(&source_root.join("a.txt"), b"A-DATA");
    write(&source_root.join("nested").join("b.txt"), b"B-DATA");
    write(
        &source_root.join("nested").join("sub").join("c.txt"),
        b"C-DATA",
    );
    let profile = dir.path().join("profile");
    fs::create_dir_all(&profile).unwrap();
    let profile_id = crate::session_store::profile_identity(&profile);
    let store = SqliteTaskStore::open_for_profile(
        profile.join(crate::session_store::SESSION_DATABASE_FILE),
        &profile_id,
    )
    .unwrap();
    let service = FileTransferService::new(store, profile_id, Some(dir.path().join("orders")));
    let auth = RoutingAuthorization::owner();
    (source_root, dest, service, auth)
}

#[test]
fn new_child_after_verification_and_during_nested_cleanup_survives() {
    for fault in [
        TransferFault::AddSourceChildAfterVerify,
        TransferFault::AddSourceChildDuringNestedCleanup,
    ] {
        let dir = tempfile::tempdir().unwrap();
        let (source_root, dest, service, auth) = dir_move_fixture(&dir);
        let mut request =
            TransferRequest::new(TransferKind::Move, vec![source_root.clone()], dest.clone());
        request.options.max_attempts = 1;
        request.options.fault = Some(fault);
        let job = service.create_job(&auth, request, 1_981_200_000).unwrap();
        service.start_job(&auth, job.id(), 1_981_200_001).unwrap();
        let partial = wait(&service, &auth, job.id());
        let root_item = &partial.items[0];
        assert_eq!(root_item.state, TransferItemState::Failed, "{fault:?}");
        assert_eq!(
            root_item.error_code.as_deref(),
            Some("cleanup_incomplete"),
            "{fault:?}"
        );
        let message = root_item.error_message.as_deref().unwrap_or_default();
        assert!(message.contains("retained"), "{fault:?}: {message}");
        assert_eq!(
            fs::read(dest.join("tree-src").join("a.txt")).unwrap(),
            b"A-DATA"
        );
        assert_eq!(
            fs::read(dest.join("tree-src").join("nested").join("b.txt")).unwrap(),
            b"B-DATA"
        );
        assert_eq!(
            fs::read(
                dest.join("tree-src")
                    .join("nested")
                    .join("sub")
                    .join("c.txt")
            )
            .unwrap(),
            b"C-DATA"
        );
        let injected = if fault == TransferFault::AddSourceChildAfterVerify {
            source_root.join(".rcux-injected-new-child")
        } else {
            source_root.join("nested").join(".rcux-injected-new-child")
        };
        assert!(
            injected.exists(),
            "{fault:?}: never-copied child must survive"
        );
        assert_eq!(
            fs::read(&injected).unwrap(),
            if fault == TransferFault::AddSourceChildAfterVerify {
                b"new child after verification".as_slice()
            } else {
                b"new child during cleanup".as_slice()
            }
        );
        assert!(source_root.exists(), "non-empty directory must remain");
    }
}

#[test]
fn partial_cleanup_error_is_retained_and_reported_with_actual_counts() {
    let _hook_guard = hook_test_lock();
    let dir = tempfile::tempdir().unwrap();
    let (source_root, dest, service, auth) = dir_move_fixture(&dir);
    let request = TransferRequest::new(TransferKind::Move, vec![source_root.clone()], dest.clone());
    let job = service.create_job(&auth, request, 1_981_200_100).unwrap();
    let id = job.id();
    let hooked = source_root.join("nested").join("b.txt");
    let hooked_for_hook = hooked.clone();
    set_cleanup_hook_for_test(Some(Arc::new(move |path| {
        if path == hooked_for_hook && path.is_file() {
            let _ = fs::remove_file(path);
            let _ = fs::create_dir(path);
            let _ = fs::write(path.join("kept-in-dir.txt"), b"KEEP");
        }
    })));
    service.start_job(&auth, id, 1_981_200_101).unwrap();
    let partial = wait(&service, &auth, id);
    set_cleanup_hook_for_test(None);
    let item = &partial.items[0];
    assert_eq!(item.state, TransferItemState::Failed);
    assert_eq!(item.error_code.as_deref(), Some("cleanup_incomplete"));
    let message = item.error_message.as_deref().unwrap_or_default();
    assert!(message.contains("removed 2 file(s)"), "{message}");
    assert!(message.contains("retained"), "{message}");
    assert!(hooked.is_dir());
    assert_eq!(fs::read(hooked.join("kept-in-dir.txt")).unwrap(), b"KEEP");
    assert!(!source_root.join("a.txt").exists());
    assert!(
        !source_root
            .join("nested")
            .join("sub")
            .join("c.txt")
            .exists()
    );
    assert_eq!(
        fs::read(dest.join("tree-src").join("nested").join("b.txt")).unwrap(),
        b"B-DATA"
    );
    assert!(!source_root.join("nested").join("sub").exists());
}

#[test]
fn stop_during_cleanup_and_restart_resume_completes_without_loss() {
    let _hook_guard = hook_test_lock();
    let dir = tempfile::tempdir().unwrap();
    let (source_root, dest, service, auth) = dir_move_fixture(&dir);
    let request = TransferRequest::new(TransferKind::Move, vec![source_root.clone()], dest.clone());
    let job = service.create_job(&auth, request, 1_981_200_200).unwrap();
    let id = job.id();
    let service_for_hook = service.clone();
    let auth_for_hook = auth.clone();
    let hook_root = source_root.clone();
    let hook_file_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let hook_calls = hook_file_calls.clone();
    set_cleanup_hook_for_test(Some(Arc::new(move |path| {
        if path.starts_with(&hook_root) && path.is_file() {
            let call = hook_calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
            if call == 2 {
                let _ = service_for_hook.request_stop(&auth_for_hook, id, 1_981_200_201);
            }
        }
    })));
    service.start_job(&auth, id, 1_981_200_202).unwrap();
    let stopped = wait(&service, &auth, id);
    set_cleanup_hook_for_test(None);
    assert_eq!(stopped.state(), TransferJobState::Stopped);
    assert_eq!(stopped.items[0].state, TransferItemState::Published);
    assert_eq!(
        fs::read(dest.join("tree-src").join("a.txt")).unwrap(),
        b"A-DATA"
    );
    assert!(
        source_root.exists(),
        "partially cleaned source tree must remain"
    );
    assert!(
        !source_root.join("a.txt").exists()
            || !source_root.join("nested").join("b.txt").exists()
            || !source_root
                .join("nested")
                .join("sub")
                .join("c.txt")
                .exists(),
        "at least one verified entry was removed before the stop barrier"
    );
    // Reopen the persisted profile and resume cleanup.
    let service2 = reopen_service(&dir);
    let auth2 = RoutingAuthorization::owner();
    service2.reconcile_startup(1_981_200_210).unwrap();
    let after = service2.get_job(&auth2, id).unwrap().unwrap();
    assert_eq!(after.state(), TransferJobState::Stopped);
    service2.resume_job(&auth2, id, 1_981_200_211).unwrap();
    let done = wait(&service2, &auth2, id);
    assert_eq!(
        done.state(),
        TransferJobState::Completed,
        "{:?}",
        done.grouped_exceptions()
    );
    assert!(!source_root.exists());
    assert_eq!(
        fs::read(dest.join("tree-src").join("nested").join("b.txt")).unwrap(),
        b"B-DATA"
    );
    assert_eq!(
        fs::read(
            dest.join("tree-src")
                .join("nested")
                .join("sub")
                .join("c.txt")
        )
        .unwrap(),
        b"C-DATA"
    );
}

#[cfg(windows)]
fn lock_directory(path: &Path) -> fs::File {
    use std::os::windows::fs::OpenOptionsExt;
    fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .custom_flags(0x0200_0000)
        .open(path)
        .unwrap()
}

#[cfg(unix)]
fn lock_directory(path: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o0)).unwrap();
    path.to_path_buf()
}

#[cfg(unix)]
fn unlock_directory(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o755));
}

#[cfg(windows)]
fn unlock_directory(_path: &Path) {}

#[test]
fn cleanup_distinguishes_missing_source_from_unreadable_source() {
    let (dir, service, auth) = fixture();
    let source_root = dir.path().join("cleanup-src");
    let dest = dir.path().join("cleanup-dest");
    fs::create_dir_all(&source_root).unwrap();
    fs::create_dir_all(&dest).unwrap();
    write(&source_root.join("x.txt"), b"XDATA");
    let request = TransferRequest::new(TransferKind::Move, vec![source_root.clone()], dest.clone());
    let job = service.create_job(&auth, request, 1_981_200_300).unwrap();
    let record = service.load_record(job.id()).unwrap().unwrap();
    let all_items = service.load_items(job.id()).unwrap();
    let cancel = CancelToken::new();
    // Unreadable source (locked directory / permissions) is distinct from absent.
    let mut unreadable = all_items[0].clone();
    unreadable.state = TransferItemState::Published;
    unreadable.source_removed = false;
    let locked_dir = lock_directory(&source_root);
    let result = handle_directory_cleanup(
        &service,
        &record,
        &mut unreadable,
        &all_items,
        &cancel,
        &record.options,
    );
    drop(locked_dir);
    unlock_directory(&source_root);
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(unreadable.state, TransferItemState::Failed);
    assert_eq!(unreadable.error_code.as_deref(), Some("source_incomplete"));
    assert!(source_root.exists());
    // Source already absent but destination evidence matches: reconcile as success.
    let mut missing = all_items[0].clone();
    missing.state = TransferItemState::Published;
    missing.source_removed = false;
    // Copy destination layout exists from planning target; create expected counterpart.
    let target_file = dest.join("cleanup-src").join("x.txt");
    fs::create_dir_all(target_file.parent().unwrap()).unwrap();
    write(&target_file, b"XDATA");
    let mut manifest_items = all_items.clone();
    manifest_items[0].kind = "dir".into();
    manifest_items[0].source_path = source_root.clone();
    manifest_items[0].target_path = dest.join("cleanup-src");
    manifest_items[0].state = TransferItemState::Succeeded;
    manifest_items[1].state = TransferItemState::Succeeded;
    manifest_items[1].target_path = target_file.clone();
    manifest_items[1].size_bytes = 5;
    fs::remove_dir_all(&source_root).unwrap();
    handle_directory_cleanup(
        &service,
        &record,
        &mut missing,
        &manifest_items,
        &cancel,
        &record.options,
    )
    .unwrap();
    assert_eq!(
        missing.state,
        TransferItemState::Succeeded,
        "code={:?} message={:?} target={} exists={} file={}",
        missing.error_code,
        missing.error_message,
        missing.target_path.display(),
        missing.target_path.exists(),
        target_file.exists()
    );
    assert!(missing.source_removed);
    // Source absent AND destination evidence missing: uncertain, not success.
    let mut uncertain = all_items[0].clone();
    uncertain.state = TransferItemState::Published;
    fs::remove_dir_all(&dest).unwrap();
    handle_directory_cleanup(
        &service,
        &record,
        &mut uncertain,
        &manifest_items,
        &cancel,
        &record.options,
    )
    .unwrap();
    assert_eq!(uncertain.state, TransferItemState::Failed);
    assert_eq!(uncertain.error_code.as_deref(), Some("recovery_uncertain"));
}

#[test]
fn priority_is_persisted_ordering_only_without_a_capacity_dispatcher() {
    let (dir, service, auth) = fixture();
    let low_src = dir.path().join("priority-low.bin");
    let high_src = dir.path().join("priority-high.bin");
    write(&low_src, &[b'L'; 200]);
    write(&high_src, b"HIGH");
    let low_dest = dir.path().join("priority-low-dest");
    let high_dest = dir.path().join("priority-high-dest");
    fs::create_dir_all(&low_dest).unwrap();
    fs::create_dir_all(&high_dest).unwrap();
    let mut low_request =
        TransferRequest::new(TransferKind::Copy, vec![low_src.clone()], low_dest.clone());
    low_request.options.priority = 1;
    low_request.options.rate_limit_bytes_per_sec = Some(1);
    low_request.options.max_attempts = 1;
    let low = service
        .create_job(&auth, low_request, 1_981_300_000)
        .unwrap();
    let mut high_request = TransferRequest::new(
        TransferKind::Copy,
        vec![high_src.clone()],
        high_dest.clone(),
    );
    high_request.options.priority = 9;
    high_request.options.max_attempts = 1;
    let high = service
        .create_job(&auth, high_request, 1_981_300_001)
        .unwrap();
    assert_eq!(
        service.priority_order().unwrap(),
        vec![high.id(), low.id()],
        "priority_order is a persisted list ordering"
    );
    service.start_job(&auth, low.id(), 1_981_300_002).unwrap();
    let mut guard = 0;
    while service.live_progress(low.id()).is_none() && guard < 100 {
        std::thread::sleep(std::time::Duration::from_millis(5));
        guard += 1;
    }
    assert!(service.live_progress(low.id()).is_some());
    // There is no constrained-capacity dispatcher: a second started job runs concurrently and
    // priority does not preempt or delay the existing worker. This records the display-only gap.
    service.start_job(&auth, high.id(), 1_981_300_003).unwrap();
    let done = wait(&service, &auth, high.id());
    assert_eq!(
        done.state(),
        TransferJobState::Completed,
        "{:?}",
        done.grouped_exceptions()
    );
    assert!(
        service.live_progress(low.id()).is_some(),
        "low-priority worker still active concurrently; priority does not gate service"
    );
    assert_eq!(
        fs::read(high_dest.join("priority-high.bin")).unwrap(),
        b"HIGH"
    );
    service
        .request_stop(&auth, low.id(), 1_981_300_004)
        .unwrap();
    let stopped = wait(&service, &auth, low.id());
    assert_eq!(stopped.state(), TransferJobState::Stopped);
}

#[test]
fn legacy_v20_same_volume_backup_candidates_are_reported_not_deleted_or_guessed() {
    let (dir, service, auth) = fixture();
    let src = dir.path().join("legacy.txt");
    let dest = dir.path().join("legacy-dest");
    fs::create_dir_all(&dest).unwrap();
    write(&src, b"OLD-ORIGINAL");
    let request = TransferRequest::new(TransferKind::Move, vec![src.clone()], dest.clone());
    let job = service.create_job(&auth, request, 1_981_400_000).unwrap();
    let record = service.load_record(job.id()).unwrap().unwrap();
    let mut item = job.items[0].clone();
    item.state = TransferItemState::Published;
    item.recovery_phase = "none".into();
    item.published = true;
    item.stage_identity = None;
    item.backup_path = None;
    item.size_bytes = 12;
    // Legacy v20 same-volume backup used an unpersisted pid/serial name. Remove source and target
    // as if the crash happened around the rename; leave the candidate backup in place.
    fs::remove_file(&src).unwrap();
    let candidate = dest.join(".legacy.txt.rcux-bak-99999-1");
    write(&candidate, b"OLD-ORIGINAL");
    recover_item_state(&record, &mut item, 1_981_400_001);
    assert_eq!(item.state, TransferItemState::Failed);
    assert_eq!(item.error_code.as_deref(), Some("recovery_uncertain"));
    let message = item.error_message.as_deref().unwrap_or_default();
    assert!(
        message.contains(&candidate.display().to_string()),
        "{message}"
    );
    assert!(message.contains("preserved"), "{message}");
    assert_eq!(fs::read(&candidate).unwrap(), b"OLD-ORIGINAL");
    assert!(!dest.join("legacy.txt").exists());
}

struct ResetCleanupHook;
impl Drop for ResetCleanupHook {
    fn drop(&mut self) {
        set_cleanup_hook_for_test(None);
    }
}

fn hook_replace_with_version_two(path: &Path, fired: &Arc<AtomicBool>) {
    if !fired.swap(true, std::sync::atomic::Ordering::SeqCst) {
        let replacement = path.with_extension("editor-save");
        fs::write(&replacement, b"version 2").unwrap();
        fs::rename(&replacement, path).unwrap();
    }
}

#[test]
fn editor_save_at_source_cleanup_survives() {
    let _guard = hook_test_lock();
    let (dir, service, auth) = fixture();
    let src = dir.path().join("draft.txt");
    let dest = dir.path().join("out");
    fs::create_dir_all(&dest).unwrap();
    write(&src, b"version 1");
    let mut request = TransferRequest::new(TransferKind::Move, vec![src.clone()], dest.clone());
    request.options.force_cross_device = true;
    request.options.max_attempts = 1;
    let job = service.create_job(&auth, request, 1_981_300_000).unwrap();
    let watched = src.clone();
    let fired = Arc::new(AtomicBool::new(false));
    let seen = fired.clone();
    let _reset = ResetCleanupHook;
    set_cleanup_hook_for_test(Some(Arc::new(move |path| {
        if path == watched.as_path() {
            hook_replace_with_version_two(path, &seen);
        }
    })));
    service.start_job(&auth, job.id(), 1_981_300_001).unwrap();
    let result = wait(&service, &auth, job.id());
    assert!(fired.load(std::sync::atomic::Ordering::SeqCst));
    assert_eq!(fs::read(dest.join("draft.txt")).unwrap(), b"version 1");
    assert_eq!(fs::read(&src).unwrap(), b"version 2");
    assert_ne!(result.state(), TransferJobState::Completed);
    let message = result.items[0].error_message.as_deref().unwrap_or_default();
    assert!(
        message.contains("draft.txt") || message.contains("preserved"),
        "{message}"
    );
    assert!(
        message.contains(&dest.join("draft.txt").display().to_string()),
        "{message}"
    );
    // Repeated resume must not delete the newer version.
    assert!(service.resume_job(&auth, job.id(), 1_981_300_002).is_ok());
    let after = wait(&service, &auth, job.id());
    assert_eq!(fs::read(dest.join("draft.txt")).unwrap(), b"version 1");
    assert_eq!(fs::read(&src).unwrap(), b"version 2");
    assert_ne!(after.state(), TransferJobState::Completed);
}

#[test]
fn editor_save_at_nested_child_cleanup_survives() {
    let _guard = hook_test_lock();
    let dir = tempfile::tempdir().unwrap();
    let (source_root, dest, service, auth) = dir_move_fixture(&dir);
    let nested_file = source_root.join("nested").join("b.txt");
    let request = TransferRequest::new(TransferKind::Move, vec![source_root.clone()], dest.clone());
    let job = service.create_job(&auth, request, 1_981_310_000).unwrap();
    let fired = Arc::new(AtomicBool::new(false));
    let seen = fired.clone();
    let _reset = ResetCleanupHook;
    let watched = nested_file.clone();
    set_cleanup_hook_for_test(Some(Arc::new(move |path| {
        if path == watched.as_path() {
            hook_replace_with_version_two(path, &seen);
        }
    })));
    service.start_job(&auth, job.id(), 1_981_310_001).unwrap();
    let result = wait(&service, &auth, job.id());
    assert!(fired.load(std::sync::atomic::Ordering::SeqCst));
    assert_eq!(
        fs::read(dest.join("tree-src").join("nested").join("b.txt")).unwrap(),
        b"B-DATA"
    );
    assert_eq!(fs::read(&nested_file).unwrap(), b"version 2");
    assert_ne!(result.state(), TransferJobState::Completed);
    // Repeat resume once more; the replaced child and published copy both survive.
    if service.resume_job(&auth, job.id(), 1_981_310_002).is_ok() {
        let _ = wait(&service, &auth, job.id());
    }
    assert_eq!(
        fs::read(dest.join("tree-src").join("nested").join("b.txt")).unwrap(),
        b"B-DATA"
    );
    assert_eq!(fs::read(&nested_file).unwrap(), b"version 2");
}

#[test]
fn changed_destination_before_source_cleanup_keeps_source() {
    let _guard = hook_test_lock();
    let (dir, service, auth) = fixture();
    let src = dir.path().join("keep.txt");
    let dest = dir.path().join("keep-out");
    fs::create_dir_all(&dest).unwrap();
    write(&src, b"source version");
    let mut request = TransferRequest::new(TransferKind::Move, vec![src.clone()], dest.clone());
    request.options.force_cross_device = true;
    request.options.max_attempts = 1;
    let job = service.create_job(&auth, request, 1_981_320_000).unwrap();
    let target = dest.join("keep.txt");
    let target_for_hook = target.clone();
    let _reset = ResetCleanupHook;
    set_cleanup_hook_for_test(Some(Arc::new(move |path| {
        if path.ends_with("keep.txt") && path != target_for_hook {
            fs::write(&target_for_hook, b"destination changed externally").unwrap();
        }
    })));
    service.start_job(&auth, job.id(), 1_981_320_001).unwrap();
    let result = wait(&service, &auth, job.id());
    assert_eq!(fs::read(&src).unwrap(), b"source version");
    assert_eq!(
        fs::read(&target).unwrap(),
        b"destination changed externally"
    );
    assert_ne!(result.state(), TransferJobState::Completed);
}

#[test]
fn stop_at_source_cleanup_with_editor_save_preserves_both_across_restart() {
    let _guard = hook_test_lock();
    let (dir, service, auth) = fixture();
    let src = dir.path().join("stop-draft.txt");
    let dest = dir.path().join("stop-out");
    fs::create_dir_all(&dest).unwrap();
    write(&src, b"version 1");
    let mut request = TransferRequest::new(TransferKind::Move, vec![src.clone()], dest.clone());
    request.options.force_cross_device = true;
    request.options.max_attempts = 1;
    let job = service.create_job(&auth, request, 1_981_330_000).unwrap();
    let id = job.id();
    let service_for_hook = service.clone();
    let auth_for_hook = auth.clone();
    let fired = Arc::new(AtomicBool::new(false));
    let seen = fired.clone();
    let watched = src.clone();
    let _reset = ResetCleanupHook;
    set_cleanup_hook_for_test(Some(Arc::new(move |path| {
        if path == watched.as_path() {
            hook_replace_with_version_two(path, &seen);
            let _ = service_for_hook.request_stop(&auth_for_hook, id, 1_981_330_001);
        }
    })));
    service.start_job(&auth, id, 1_981_330_002).unwrap();
    let stopped = wait(&service, &auth, id);
    assert!(fired.load(std::sync::atomic::Ordering::SeqCst));
    assert_eq!(fs::read(dest.join("stop-draft.txt")).unwrap(), b"version 1");
    assert_eq!(fs::read(&src).unwrap(), b"version 2");
    assert!(matches!(
        stopped.state(),
        TransferJobState::Stopped | TransferJobState::Paused
    ));
    let service2 = reopen_service(&dir);
    let auth2 = auth.clone();
    service2.reconcile_startup(1_981_330_010).unwrap();
    for attempt in 0..2 {
        if service2
            .resume_job(&auth2, id, 1_981_330_011 + attempt)
            .is_ok()
        {
            let _ = wait(&service2, &auth2, id);
        }
        assert_eq!(fs::read(dest.join("stop-draft.txt")).unwrap(), b"version 1");
        assert_eq!(fs::read(&src).unwrap(), b"version 2");
    }
}

#[test]
fn remove_source_after_publish_requires_verified_destination_when_source_exists() {
    let (dir, service, auth) = fixture();
    let src = dir.path().join("target-check.txt");
    let dest = dir.path().join("target-check-out");
    fs::create_dir_all(&dest).unwrap();
    write(&src, b"published data");
    write(&dest.join("target-check.txt"), b"published data");
    let request = TransferRequest::new(TransferKind::Move, vec![src.clone()], dest.clone());
    let job = service.create_job(&auth, request, 1_981_340_000).unwrap();
    let record = service.load_record(job.id()).unwrap().unwrap();
    let mut item = job.items[0].clone();
    item.state = TransferItemState::Published;
    item.published = true;
    item.published_snapshot = Some(
        serde_json::to_string(&PathSnapshot {
            exists: true,
            kind: "file".into(),
            identity: Some("win:0:0".into()),
            len: 1,
            modified_nanos: Some(1),
        })
        .unwrap(),
    );
    let cancel = CancelToken::new();
    let outcome = remove_source_after_publish(
        &service,
        &record,
        &mut item,
        &cancel,
        &record.options,
        1_981_340_001,
    )
    .unwrap();
    assert!(matches!(outcome, ItemExecution::Failure(_)));
    assert_eq!(fs::read(&src).unwrap(), b"published data");
    assert_eq!(
        fs::read(dest.join("target-check.txt")).unwrap(),
        b"published data"
    );
}

struct ResetPublicationHook;
impl Drop for ResetPublicationHook {
    fn drop(&mut self) {
        rc_core::ops::set_publication_hook_for_test(None);
    }
}

#[test]
fn late_competitor_after_final_check_survives_publication_and_restart() {
    let _guard = hook_test_lock();
    for move_it in [false, true] {
        let (dir, service, auth) = fixture();
        let label = if move_it { "late-move" } else { "late-copy" };
        let src = dir.path().join(format!("{label}.txt"));
        let dest = dir.path().join(format!("{label}-dest"));
        fs::create_dir_all(&dest).unwrap();
        write(&src, b"NEW-DATA");
        let target = dest.join(format!("{label}.txt"));
        write(&target, b"ORIGINAL-DATA");
        let mut request = TransferRequest::new(
            if move_it {
                TransferKind::Move
            } else {
                TransferKind::Copy
            },
            vec![src.clone()],
            dest.clone(),
        );
        request.options.overwrite = OverwriteMode::Overwrite;
        request.options.max_attempts = 1;
        let job = service.create_job(&auth, request, 1_981_350_000).unwrap();
        let id = job.id();
        let hook_target = target.clone();
        let fired = Arc::new(AtomicBool::new(false));
        let seen = fired.clone();
        let _reset = ResetPublicationHook;
        rc_core::ops::set_publication_hook_for_test(Some(Arc::new(move |point, path| {
            if point == PublicationPoint::AfterFinalExistenceCheck
                && path == hook_target.as_path()
                && !seen.swap(true, std::sync::atomic::Ordering::SeqCst)
            {
                fs::write(path, b"COMPETING-WRITER").unwrap();
            }
        })));
        service.start_job(&auth, id, 1_981_350_001).unwrap();
        let result = wait(&service, &auth, id);
        assert!(fired.load(std::sync::atomic::Ordering::SeqCst), "{label}");
        assert_ne!(result.state(), TransferJobState::Completed, "{label}");
        assert_eq!(fs::read(&target).unwrap(), b"COMPETING-WRITER", "{label}");
        assert_eq!(fs::read(&src).unwrap(), b"NEW-DATA", "{label}");
        let backup = result.items[0]
            .backup_path
            .clone()
            .expect("previous destination backup must be preserved");
        assert_eq!(fs::read(&backup).unwrap(), b"ORIGINAL-DATA", "{label}");
        let message = result.items[0].error_message.as_deref().unwrap_or_default();
        assert!(
            message.contains(&backup.display().to_string()),
            "{label}: {message}"
        );
        // Reopen: startup reconcile must keep both the competing destination and the backup.
        let service2 = reopen_service(&dir);
        let auth2 = auth.clone();
        service2.reconcile_startup(1_981_350_010).unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"COMPETING-WRITER", "{label}");
        assert_eq!(fs::read(&backup).unwrap(), b"ORIGINAL-DATA", "{label}");
        assert_eq!(fs::read(&src).unwrap(), b"NEW-DATA", "{label}");
        if service2
            .resume_job(&auth2, id, 1_981_350_011 + u8::from(move_it) as i64)
            .is_ok()
        {
            let _ = wait(&service2, &auth2, id);
        }
        assert_eq!(fs::read(&target).unwrap(), b"COMPETING-WRITER", "{label}");
        assert_eq!(fs::read(&backup).unwrap(), b"ORIGINAL-DATA", "{label}");
        assert_eq!(fs::read(&src).unwrap(), b"NEW-DATA", "{label}");
    }
}

#[test]
fn rollback_restore_race_preserves_competitor_and_backup() {
    let _guard = hook_test_lock();
    let (dir, service, auth) = fixture();
    let src = dir.path().join("rollback-race.txt");
    let dest = dir.path().join("rollback-race-dest");
    fs::create_dir_all(&dest).unwrap();
    write(&src, b"NEW-ROLLBACK");
    let target = dest.join("rollback-race.txt");
    write(&target, b"ORIGINAL-ROLLBACK");
    let mut request = TransferRequest::new(TransferKind::Copy, vec![src.clone()], dest.clone());
    request.options.overwrite = OverwriteMode::Overwrite;
    request.options.max_attempts = 1;
    request.options.fault = Some(TransferFault::FailStageRename);
    let job = service.create_job(&auth, request, 1_981_360_000).unwrap();
    let hook_target = target.clone();
    let fired = Arc::new(AtomicBool::new(false));
    let seen = fired.clone();
    let _reset = ResetPublicationHook;
    rc_core::ops::set_publication_hook_for_test(Some(Arc::new(move |point, path| {
        if point == PublicationPoint::BeforeRestoreRename
            && path == hook_target.as_path()
            && !seen.swap(true, std::sync::atomic::Ordering::SeqCst)
        {
            fs::write(path, b"COMPETING-AT-RESTORE").unwrap();
        }
    })));
    service.start_job(&auth, job.id(), 1_981_360_001).unwrap();
    let result = wait(&service, &auth, job.id());
    assert!(fired.load(std::sync::atomic::Ordering::SeqCst));
    assert_eq!(fs::read(&target).unwrap(), b"COMPETING-AT-RESTORE");
    assert_eq!(fs::read(&src).unwrap(), b"NEW-ROLLBACK");
    let backup = result.items[0]
        .backup_path
        .clone()
        .expect("rollback backup must remain");
    assert_eq!(fs::read(&backup).unwrap(), b"ORIGINAL-ROLLBACK");
    assert_ne!(result.state(), TransferJobState::Completed);
}

#[test]
fn startup_restore_race_preserves_competitor_and_backup() {
    let _guard = hook_test_lock();
    let (dir, service, auth) = fixture();
    let src = dir.path().join("startup-race.txt");
    let dest = dir.path().join("startup-race-dest");
    fs::create_dir_all(&dest).unwrap();
    write(&src, b"NEW-STARTUP");
    let target = dest.join("startup-race.txt");
    write(&target, b"ORIGINAL-STARTUP");
    let mut request = TransferRequest::new(TransferKind::Copy, vec![src.clone()], dest.clone());
    request.options.overwrite = OverwriteMode::Overwrite;
    request.options.max_attempts = 1;
    request.options.fault = Some(TransferFault::InterruptAfterBackup);
    let job = service.create_job(&auth, request, 1_981_370_000).unwrap();
    let id = job.id();
    service.start_job(&auth, id, 1_981_370_001).unwrap();
    let crashed = wait(&service, &auth, id);
    let backup = crashed.items[0].backup_path.clone().unwrap();
    assert_eq!(fs::read(&backup).unwrap(), b"ORIGINAL-STARTUP");
    assert!(!target.exists());
    let hook_target = target.clone();
    let fired = Arc::new(AtomicBool::new(false));
    let seen = fired.clone();
    let _reset = ResetPublicationHook;
    rc_core::ops::set_publication_hook_for_test(Some(Arc::new(move |point, path| {
        if point == PublicationPoint::BeforeRestoreRename
            && path == hook_target.as_path()
            && !seen.swap(true, std::sync::atomic::Ordering::SeqCst)
        {
            fs::write(path, b"COMPETING-AT-STARTUP").unwrap();
        }
    })));
    let service2 = reopen_service(&dir);
    let auth2 = auth.clone();
    service2.reconcile_startup(1_981_370_010).unwrap();
    assert!(fired.load(std::sync::atomic::Ordering::SeqCst));
    assert_eq!(fs::read(&target).unwrap(), b"COMPETING-AT-STARTUP");
    assert_eq!(fs::read(&backup).unwrap(), b"ORIGINAL-STARTUP");
    assert_eq!(fs::read(&src).unwrap(), b"NEW-STARTUP");
    let job_after = service2.get_job(&auth2, id).unwrap().unwrap();
    assert_eq!(job_after.items[0].state, TransferItemState::Failed);
    assert_eq!(
        job_after.items[0].error_code.as_deref(),
        Some("recovery_conflict")
    );
}

#[test]
fn cleanup_claim_journal_restores_mismatch_and_preserves_conflicts() {
    let (dir, service, auth) = fixture();
    let src = dir.path().join("claimed.txt");
    let dest = dir.path().join("claimed-out");
    fs::create_dir_all(&dest).unwrap();
    write(&src, b"version 1");
    write(&dest.join("claimed.txt"), b"version 1");
    let mut request = TransferRequest::new(TransferKind::Move, vec![src.clone()], dest.clone());
    request.options.force_cross_device = true;
    let job = service.create_job(&auth, request, 1_981_380_000).unwrap();
    let mut item = job.items[0].clone();
    item.state = TransferItemState::Published;
    item.published = true;
    item.recovery_phase = "published".into();
    item.published_snapshot =
        Some(serde_json::to_string(&snapshot_path(&dest.join("claimed.txt"))).unwrap());
    // Simulate a crash where the source path had been claimed and the claimed object is a newer
    // version than the verified snapshot.
    let claim = ops::cleanup_claim_path(&src);
    fs::remove_file(&src).unwrap();
    write(&claim, b"version 2");
    item.cleanup_claim_path = Some(claim.clone());
    reconcile_cleanup_claim(&mut item, 1_981_380_001);
    assert!(item.cleanup_claim_path.is_none());
    assert_eq!(fs::read(&src).unwrap(), b"version 2");
    assert_eq!(fs::read(dest.join("claimed.txt")).unwrap(), b"version 1");
    assert!(!claim.exists());
    assert!(
        item.warnings
            .iter()
            .any(|w| w.contains("Restored source object"))
    );

    // Conflict: the original source path is occupied by yet another version while the private
    // claim holds the newer claimed version; everything is preserved and reported.
    let claim2 = ops::cleanup_claim_path(&src);
    write(&claim2, b"version 2-claimed");
    write(&src, b"version 3-newer");
    item.cleanup_claim_path = Some(claim2.clone());
    item.state = TransferItemState::Published;
    item.error_code = None;
    item.error_message = None;
    reconcile_cleanup_claim(&mut item, 1_981_380_002);
    assert_eq!(item.state, TransferItemState::Failed);
    assert_eq!(item.error_code.as_deref(), Some("recovery_conflict"));
    assert_eq!(item.cleanup_claim_path.as_deref(), Some(claim2.as_path()));
    let message = item.error_message.as_deref().unwrap_or_default();
    assert!(message.contains(&claim2.display().to_string()), "{message}");
    assert!(message.contains(&src.display().to_string()), "{message}");
    assert_eq!(fs::read(&src).unwrap(), b"version 3-newer");
    assert_eq!(fs::read(&claim2).unwrap(), b"version 2-claimed");
    assert_eq!(fs::read(dest.join("claimed.txt")).unwrap(), b"version 1");
    // Repeated reconciliation is stable and deletes nothing.
    reconcile_cleanup_claim(&mut item, 1_981_380_003);
    assert_eq!(fs::read(&src).unwrap(), b"version 3-newer");
    assert_eq!(fs::read(&claim2).unwrap(), b"version 2-claimed");
    assert_eq!(item.state, TransferItemState::Failed);

    // Matching verified duplicate claim with destination intact is safely removed.
    let (dir2, service2, auth2) = fixture();
    let src2 = dir2.path().join("match.txt");
    let dest2 = dir2.path().join("match-out");
    fs::create_dir_all(&dest2).unwrap();
    write(&src2, b"version 1");
    write(&dest2.join("match.txt"), b"version 1");
    let mut request2 = TransferRequest::new(TransferKind::Move, vec![src2.clone()], dest2.clone());
    request2.options.force_cross_device = true;
    let job2 = service2
        .create_job(&auth2, request2, 1_981_380_004)
        .unwrap();
    let mut item2 = job2.items[0].clone();
    item2.state = TransferItemState::Published;
    item2.published = true;
    item2.recovery_phase = "published".into();
    item2.published_snapshot =
        Some(serde_json::to_string(&snapshot_path(&dest2.join("match.txt"))).unwrap());
    let matching_claim = ops::cleanup_claim_path(&src2);
    assert!(ops::rename_no_replace(&src2, &matching_claim).is_ok());
    item2.cleanup_claim_path = Some(matching_claim.clone());
    reconcile_cleanup_claim(&mut item2, 1_981_380_005);
    assert!(item2.cleanup_claim_path.is_none());
    assert!(!matching_claim.exists());
    assert_eq!(fs::read(dest2.join("match.txt")).unwrap(), b"version 1");
}

#[test]
fn same_content_destination_identity_change_keeps_source() {
    let _guard = hook_test_lock();
    let (dir, service, auth) = fixture();
    let src = dir.path().join("identity.txt");
    let dest = dir.path().join("identity-out");
    fs::create_dir_all(&dest).unwrap();
    write(&src, b"identical bytes");
    let mut request = TransferRequest::new(TransferKind::Move, vec![src.clone()], dest.clone());
    request.options.force_cross_device = true;
    request.options.max_attempts = 1;
    let job = service.create_job(&auth, request, 1_981_390_000).unwrap();
    let target = dest.join("identity.txt");
    let target_for_hook = target.clone();
    let src_for_hook = src.clone();
    let fired = Arc::new(AtomicBool::new(false));
    let seen = fired.clone();
    let _reset = ResetCleanupHook;
    set_cleanup_hook_for_test(Some(Arc::new(move |path| {
        if path == src_for_hook.as_path() && !seen.swap(true, std::sync::atomic::Ordering::SeqCst) {
            let replacement = target_for_hook.with_extension("new-object");
            fs::write(&replacement, b"identical bytes").unwrap();
            fs::rename(&replacement, &target_for_hook).unwrap();
        }
    })));
    service.start_job(&auth, job.id(), 1_981_390_001).unwrap();
    let result = wait(&service, &auth, job.id());
    assert!(fired.load(std::sync::atomic::Ordering::SeqCst));
    assert_ne!(result.state(), TransferJobState::Completed);
    assert_eq!(fs::read(&src).unwrap(), b"identical bytes");
    assert_eq!(fs::read(&target).unwrap(), b"identical bytes");
}

struct ResetFallbackTest;
impl Drop for ResetFallbackTest {
    fn drop(&mut self) {
        rc_core::ops::set_no_replace_fallback_for_test(None, None);
    }
}

#[test]
fn fallback_claim_source_replacement_preserves_both_and_recovers_after_reopen() {
    let _guard = hook_test_lock();
    let (dir, service, auth) = fixture();
    let src = dir.path().join("fallback-move.txt");
    let dest = dir.path().join("fallback-move-out");
    fs::create_dir_all(&dest).unwrap();
    write(&src, b"source version 1");
    let mut request = TransferRequest::new(TransferKind::Move, vec![src.clone()], dest.clone());
    request.options.force_cross_device = true;
    request.options.max_attempts = 1;
    let job = service.create_job(&auth, request, 1_981_400_000).unwrap();
    let id = job.id();
    let target = dest.join("fallback-move.txt");
    let hook_src = src.clone();
    let fired = Arc::new(AtomicBool::new(false));
    let seen = fired.clone();
    let _reset = ResetFallbackTest;
    rc_core::ops::set_no_replace_fallback_for_test(
        Some(src.clone()),
        Some(Arc::new(move |point, from, _to| {
            if point == rc_core::ops::NoReplaceFallbackPoint::AfterLink
                && from == hook_src.as_path()
                && !seen.swap(true, std::sync::atomic::Ordering::SeqCst)
            {
                let replacement = hook_src.with_extension("editor-save");
                fs::write(&replacement, b"source version 2").unwrap();
                fs::rename(&replacement, &hook_src).unwrap();
            }
            Ok(())
        })),
    );
    service.start_job(&auth, id, 1_981_400_001).unwrap();
    let result = wait(&service, &auth, id);
    assert!(fired.load(std::sync::atomic::Ordering::SeqCst));
    assert_ne!(result.state(), TransferJobState::Completed);
    assert_eq!(fs::read(&src).unwrap(), b"source version 2");
    assert_eq!(fs::read(&target).unwrap(), b"source version 1");
    let claim = result.items[0]
        .cleanup_claim_path
        .clone()
        .expect("fallback claim must remain journaled for recovery");
    assert_eq!(fs::read(&claim).unwrap(), b"source version 1");

    // Reopen the profile: recovery inspects the journaled claim, keeps the newer source v2 and
    // the verified destination v1, and removes only the redundant private claim duplicate.
    let service2 = reopen_service(&dir);
    let auth2 = auth.clone();
    service2.reconcile_startup(1_981_400_010).unwrap();
    assert_eq!(fs::read(&src).unwrap(), b"source version 2");
    assert_eq!(fs::read(&target).unwrap(), b"source version 1");
    assert!(!claim.exists(), "matching duplicate claim is cleaned");
    let recovered = service2.get_job(&auth2, id).unwrap().unwrap();
    assert_eq!(recovered.items[0].state, TransferItemState::Failed);
    assert_eq!(
        recovered.items[0].error_code.as_deref(),
        Some("source_changed_after_publish")
    );
    assert!(recovered.items[0].cleanup_claim_path.is_none());
    let message = recovered.items[0].error_message.as_deref().unwrap_or("");
    assert!(message.contains(&src.display().to_string()), "{message}");
    assert!(message.contains(&target.display().to_string()), "{message}");
}
