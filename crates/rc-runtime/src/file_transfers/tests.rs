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
    let mut record = service.load_record(job.id()).unwrap().unwrap();
    record.destination_identity = destination_identity(&dest);
    record.state = TransferJobState::Paused;
    record.submitted = false;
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
    // Submission return is the synchronous start_job call only; waiting for the worker is a
    // separate phase (the earlier CORE.UX.3 print labelled start+wait as `dispatch_return`).
    let submit_return_ms = started.elapsed().as_secs_f64() * 1000.0;
    let wait_started = std::time::Instant::now();
    let queued = wait(&service, &auth, job.id());
    let wait_ms = wait_started.elapsed().as_secs_f64() * 1000.0;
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
        "BENCH large_64MiB baseline_no_verify={:.3}s={:.1}MiB/s queue_no_verify={:.3}s={:.1}MiB/s submit_return={:.3}ms wait={:.1}ms queue_verify_on={:.3}s={:.1}MiB/s retries=0",
        baseline_elapsed.as_secs_f64(),
        mib / baseline_elapsed.as_secs_f64(),
        queue_elapsed.as_secs_f64(),
        mib / queue_elapsed.as_secs_f64(),
        submit_return_ms,
        wait_ms,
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
    let create_started = std::time::Instant::now();
    let job = service.create_job(&auth, request, 1_990_000_020).unwrap();
    let many_create = create_started.elapsed();
    // Historical label: `queue` below excludes planning+persistence (create_job) and measures
    // only execution after start_job until wait returns.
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
        "BENCH many_small_1000x4KiB baseline={:.3}s={:.0}files/s queue_execution_after_create={:.3}s={:.0}files/s create_plan_persist={:.3}s total_create_plus_execution={:.3}s retries=0",
        base_many.as_secs_f64(),
        1000.0 / base_many.as_secs_f64(),
        queue_many.as_secs_f64(),
        1000.0 / queue_many.as_secs_f64(),
        many_create.as_secs_f64(),
        (many_create + queue_many).as_secs_f64()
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
fn priority_is_a_bounded_dispatcher_not_a_display_order() {
    let (dir, service, auth) = fixture();
    service.set_dispatch_limits_for_test(1, 1);
    let low_src = dir.path().join("src/low.bin");
    let high_src = dir.path().join("src/high.bin");
    let dest = dir.path().join("dest");
    fs::create_dir_all(&dest).unwrap();
    write(&low_src, b"LOW");
    write(&high_src, b"HIGH");
    let mut low_request =
        TransferRequest::new(TransferKind::Copy, vec![low_src.clone()], dest.clone());
    low_request.options.priority = 1;
    low_request.options.max_attempts = 1;
    let low = service
        .create_job(&auth, low_request, 1_981_300_000)
        .unwrap();
    let mut high_request =
        TransferRequest::new(TransferKind::Copy, vec![high_src.clone()], dest.clone());
    high_request.options.priority = 9;
    high_request.options.max_attempts = 1;
    let high = service
        .create_job(&auth, high_request, 1_981_300_001)
        .unwrap();
    assert_eq!(service.priority_order().unwrap(), vec![high.id(), low.id()]);
    service.start_job(&auth, low.id(), 1_981_300_002).unwrap();
    service.start_job(&auth, high.id(), 1_981_300_003).unwrap();
    let done = wait(&service, &auth, high.id());
    assert_eq!(
        done.state(),
        TransferJobState::Completed,
        "{:?}",
        done.grouped_exceptions()
    );
    let low_done = wait(&service, &auth, low.id());
    assert_eq!(low_done.state(), TransferJobState::Completed);
    assert_eq!(fs::read(dest.join("high.bin")).unwrap(), b"HIGH");
    assert_eq!(fs::read(dest.join("low.bin")).unwrap(), b"LOW");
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

mod coreux3_dispatch_tests {
    use super::*;
    use std::sync::Condvar;
    use std::time::{Duration, Instant};

    struct HookGate {
        state: Mutex<(bool, bool)>,
        cv: Condvar,
    }

    impl HookGate {
        fn new() -> Self {
            Self {
                state: Mutex::new((false, false)),
                cv: Condvar::new(),
            }
        }

        fn enter(&self) {
            let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
            state.0 = true;
            self.cv.notify_all();
            let deadline = Instant::now() + Duration::from_secs(8);
            while !state.1 {
                let now = Instant::now();
                if now >= deadline {
                    break;
                }
                let (guard, _) = self
                    .cv
                    .wait_timeout(state, (deadline - now).min(Duration::from_millis(100)))
                    .unwrap_or_else(|p| p.into_inner());
                state = guard;
            }
        }

        fn wait_entered(&self, timeout: Duration) -> bool {
            let deadline = Instant::now() + timeout;
            let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
            while !state.0 {
                let now = Instant::now();
                if now >= deadline {
                    return false;
                }
                let (guard, _) = self
                    .cv
                    .wait_timeout(state, (deadline - now).min(Duration::from_millis(50)))
                    .unwrap_or_else(|p| p.into_inner());
                state = guard;
            }
            true
        }

        fn release(&self) {
            let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
            state.1 = true;
            self.cv.notify_all();
        }
    }

    struct TwoPartyGate {
        state: Mutex<(usize, bool)>,
        cv: Condvar,
    }

    impl TwoPartyGate {
        fn new() -> Self {
            Self {
                state: Mutex::new((0, false)),
                cv: Condvar::new(),
            }
        }

        fn enter(&self) {
            let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
            state.0 += 1;
            if state.0 >= 2 {
                state.1 = true;
                self.cv.notify_all();
            }
            let deadline = Instant::now() + Duration::from_secs(8);
            while !state.1 {
                let now = Instant::now();
                if now >= deadline {
                    break;
                }
                let (guard, _) = self
                    .cv
                    .wait_timeout(state, (deadline - now).min(Duration::from_millis(100)))
                    .unwrap_or_else(|p| p.into_inner());
                state = guard;
            }
        }

        fn both(&self) -> bool {
            self.state.lock().unwrap_or_else(|p| p.into_inner()).1
        }
    }

    struct ResetCoreUx3Hooks;

    impl Drop for ResetCoreUx3Hooks {
        fn drop(&mut self) {
            rc_core::ops::set_publication_hook_for_test(None);
            set_cleanup_hook_for_test(None);
            set_planning_delay_for_test(None);
            set_planning_entry_hook_for_test(None);
            set_planning_commit_hook_for_test(None);
        }
    }

    fn pattern(len: usize, seed: u8) -> Vec<u8> {
        (0..len)
            .map(|index| (index as u8).wrapping_mul(31).wrapping_add(seed))
            .collect()
    }

    fn names(order: &Arc<Mutex<Vec<String>>>) -> Vec<String> {
        order.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    fn publish_recorder(
        order: &Arc<Mutex<Vec<String>>>,
        scope: &Path,
        gate_target: Option<(PathBuf, Arc<HookGate>)>,
    ) -> rc_core::ops::PublicationHook {
        let order = order.clone();
        let scope = scope.to_path_buf();
        Arc::new(move |point, path| {
            if point != PublicationPoint::AfterFinalExistenceCheck || !path.starts_with(&scope) {
                return;
            }
            order
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .push(path.file_name().unwrap().to_string_lossy().into_owned());
            if let Some((target, gate)) = &gate_target
                && path == target.as_path()
            {
                gate.enter();
            }
        })
    }

    fn create_copy(
        service: &FileTransferService,
        auth: &RoutingAuthorization,
        sources: Vec<PathBuf>,
        destination: &Path,
        priority: u8,
        now: i64,
    ) -> u64 {
        let mut request =
            TransferRequest::new(TransferKind::Copy, sources, destination.to_path_buf());
        request.options.priority = priority;
        request.options.max_attempts = 1;
        service.create_job(auth, request, now).unwrap().id()
    }

    fn wait_progress_bytes(
        service: &FileTransferService,
        auth: &RoutingAuthorization,
        id: u64,
        minimum: u64,
        timeout: Duration,
    ) -> u64 {
        let deadline = Instant::now() + timeout;
        loop {
            if let Ok(Some(job)) = service.get_job(auth, id) {
                if job.bytes_done >= minimum {
                    return job.bytes_done;
                }
                if job.state().is_terminal() {
                    return job.bytes_done;
                }
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for progress of job {id}"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn acceptance_one_slot_urgent_publishes_at_boundary_then_original_resumes() {
        let _guard = hook_test_lock();
        let _reset = ResetCoreUx3Hooks;
        let (dir, service, auth) = fixture();
        service.set_dispatch_limits_for_test(1, 1);
        let src = dir.path().join("src");
        let dest = dir.path().join("dest");
        fs::create_dir_all(&dest).unwrap();
        let low1 = src.join("low1.bin");
        let low2 = src.join("low2.bin");
        let medium = src.join("medium.txt");
        let urgent = src.join("urgent.txt");
        write(&low1, &pattern(4096, 1));
        write(&low2, &pattern(4096, 2));
        write(&medium, &pattern(512, 3));
        write(&urgent, &pattern(256, 4));
        let low = create_copy(
            &service,
            &auth,
            vec![low1.clone(), low2.clone()],
            &dest,
            1,
            1_982_000_000,
        );
        let medium_id = create_copy(
            &service,
            &auth,
            vec![medium.clone()],
            &dest,
            5,
            1_982_000_001,
        );
        let urgent_id = create_copy(
            &service,
            &auth,
            vec![urgent.clone()],
            &dest,
            9,
            1_982_000_002,
        );
        let order = Arc::new(Mutex::new(Vec::new()));
        let gate = Arc::new(HookGate::new());
        let gate_target = dest.join("low1.bin");
        rc_core::ops::set_publication_hook_for_test(Some(publish_recorder(
            &order,
            &dest,
            Some((gate_target.clone(), gate.clone())),
        )));
        service.start_job(&auth, low, 1_982_000_003).unwrap();
        assert!(
            gate.wait_entered(Duration::from_secs(5)),
            "first file reached publication barrier"
        );
        assert!(service.live_progress(low).is_some());
        service.start_job(&auth, medium_id, 1_982_000_004).unwrap();
        service.start_job(&auth, urgent_id, 1_982_000_005).unwrap();
        let urgent_job = service.get_job(&auth, urgent_id).unwrap().unwrap();
        assert_eq!(urgent_job.state(), TransferJobState::Queued);
        assert!(
            urgent_job
                .queue_reason
                .as_deref()
                .is_some_and(|reason| reason.starts_with("waiting_bottleneck")),
            "queue diagnostic: {:?}",
            urgent_job.queue_reason
        );
        let medium_job = service.get_job(&auth, medium_id).unwrap().unwrap();
        assert_eq!(medium_job.state(), TransferJobState::Queued);
        gate.release();
        let medium_done = wait(&service, &auth, medium_id);
        let urgent_done = wait(&service, &auth, urgent_id);
        let low_done = wait(&service, &auth, low);
        assert_eq!(
            medium_done.state(),
            TransferJobState::Completed,
            "{:?}",
            medium_done.grouped_exceptions()
        );
        assert_eq!(
            urgent_done.state(),
            TransferJobState::Completed,
            "{:?}",
            urgent_done.grouped_exceptions()
        );
        assert_eq!(
            low_done.state(),
            TransferJobState::Completed,
            "{:?}",
            low_done.grouped_exceptions()
        );
        let observed = names(&order);
        assert_eq!(
            observed,
            vec!["low1.bin", "urgent.txt", "medium.txt", "low2.bin"],
            "urgent document must publish at the next file boundary; original resumes without rewriting low1"
        );
        assert_eq!(
            observed.iter().filter(|name| *name == "low1.bin").count(),
            1
        );
        assert_eq!(fs::read(dest.join("low1.bin")).unwrap(), pattern(4096, 1));
        assert_eq!(fs::read(dest.join("low2.bin")).unwrap(), pattern(4096, 2));
        assert_eq!(fs::read(dest.join("medium.txt")).unwrap(), pattern(512, 3));
        assert_eq!(fs::read(dest.join("urgent.txt")).unwrap(), pattern(256, 4));
        assert_eq!(low_done.succeeded_items, 2);
        assert_no_temp_files(&dest);
    }

    #[test]
    fn equal_priority_order_and_reprioritization_while_queued() {
        let _guard = hook_test_lock();
        let _reset = ResetCoreUx3Hooks;
        let (dir, service, auth) = fixture();
        service.set_dispatch_limits_for_test(1, 1);
        let src = dir.path().join("src");
        let dest = dir.path().join("dest");
        fs::create_dir_all(&dest).unwrap();
        for name in ["block.bin", "a.bin", "b.bin", "c.bin"] {
            write(&src.join(name), &pattern(128, name.len() as u8));
        }
        let blocker = create_copy(
            &service,
            &auth,
            vec![src.join("block.bin")],
            &dest,
            9,
            1_982_100_000,
        );
        let order = Arc::new(Mutex::new(Vec::new()));
        let gate = Arc::new(HookGate::new());
        let gate_target = dest.join("block.bin");
        rc_core::ops::set_publication_hook_for_test(Some(publish_recorder(
            &order,
            &dest,
            Some((gate_target.clone(), gate.clone())),
        )));
        service.start_job(&auth, blocker, 1_982_100_001).unwrap();
        assert!(gate.wait_entered(Duration::from_secs(5)));
        let a = create_copy(
            &service,
            &auth,
            vec![src.join("a.bin")],
            &dest,
            5,
            1_982_100_002,
        );
        let b = create_copy(
            &service,
            &auth,
            vec![src.join("b.bin")],
            &dest,
            5,
            1_982_100_003,
        );
        let c = create_copy(
            &service,
            &auth,
            vec![src.join("c.bin")],
            &dest,
            1,
            1_982_100_004,
        );
        service.start_job(&auth, a, 1_982_100_005).unwrap();
        service.start_job(&auth, b, 1_982_100_006).unwrap();
        service.start_job(&auth, c, 1_982_100_007).unwrap();
        service.set_priority(&auth, c, 9, 1_982_100_008).unwrap();
        let record = service.load_record(c).unwrap().unwrap();
        assert_eq!(record.options.priority, 9);
        assert_eq!(
            record.effective.priority, None,
            "not applied before a boundary"
        );
        gate.release();
        for id in [blocker, a, b, c] {
            let done = wait(&service, &auth, id);
            assert_eq!(
                done.state(),
                TransferJobState::Completed,
                "job {id}: {:?} reason {:?}",
                done.grouped_exceptions(),
                done.record.reason
            );
        }
        assert_eq!(names(&order), vec!["block.bin", "c.bin", "a.bin", "b.bin"]);
    }

    fn configure_keys(service: &FileTransferService, id: u64, keys: Vec<String>) {
        let mut record = service.load_record(id).unwrap().unwrap();
        record.bottleneck_keys = keys;
        service.save_record(&mut record).unwrap();
    }

    #[test]
    fn two_independent_resource_keys_run_concurrently_and_bounded() {
        let _guard = hook_test_lock();
        let _reset = ResetCoreUx3Hooks;
        let (dir, service, auth) = fixture();
        service.set_dispatch_limits_for_test(2, 1);
        let src = dir.path().join("src");
        let dest_a = dir.path().join("dest-a");
        let dest_b = dir.path().join("dest-b");
        fs::create_dir_all(&dest_a).unwrap();
        fs::create_dir_all(&dest_b).unwrap();
        write(&src.join("a.bin"), &pattern(2048, 7));
        write(&src.join("b.bin"), &pattern(2048, 8));
        let a = create_copy(
            &service,
            &auth,
            vec![src.join("a.bin")],
            &dest_a,
            5,
            1_982_200_000,
        );
        let b = create_copy(
            &service,
            &auth,
            vec![src.join("b.bin")],
            &dest_b,
            5,
            1_982_200_001,
        );
        configure_keys(&service, a, vec!["sim:device-a".into()]);
        configure_keys(&service, b, vec!["sim:device-b".into()]);
        let gate = Arc::new(TwoPartyGate::new());
        let max_running = Arc::new(Mutex::new(0usize));
        let target_a = dest_a.join("a.bin");
        let target_b = dest_b.join("b.bin");
        let service_for_hook = service.clone();
        let gate_hook = gate.clone();
        let max_hook = max_running.clone();
        rc_core::ops::set_publication_hook_for_test(Some(Arc::new(move |point, path| {
            if point == PublicationPoint::AfterFinalExistenceCheck
                && (path == target_a.as_path() || path == target_b.as_path())
            {
                let running = service_for_hook
                    .inner
                    .dispatch
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .running
                    .len();
                let mut max = max_hook.lock().unwrap_or_else(|p| p.into_inner());
                *max = (*max).max(running);
                drop(max);
                gate_hook.enter();
            }
        })));
        service.start_job(&auth, a, 1_982_200_002).unwrap();
        service.start_job(&auth, b, 1_982_200_003).unwrap();
        let a_done = wait(&service, &auth, a);
        let b_done = wait(&service, &auth, b);
        assert!(
            gate.both(),
            "both independent destinations reached publication concurrently"
        );
        assert_eq!(
            *max_running.lock().unwrap(),
            2,
            "bounded global concurrency of two slots"
        );
        assert_eq!(
            a_done.state(),
            TransferJobState::Completed,
            "{:?}",
            a_done.grouped_exceptions()
        );
        assert_eq!(
            b_done.state(),
            TransferJobState::Completed,
            "{:?}",
            b_done.grouped_exceptions()
        );
        assert_eq!(fs::read(dest_a.join("a.bin")).unwrap(), pattern(2048, 7));
        assert_eq!(fs::read(dest_b.join("b.bin")).unwrap(), pattern(2048, 8));
    }

    #[test]
    fn paused_disconnected_job_releases_slot_and_never_auto_restarts_until_user_resumes() {
        let _guard = hook_test_lock();
        let _reset = ResetCoreUx3Hooks;
        let (dir, service, auth) = fixture();
        service.set_dispatch_limits_for_test(1, 1);
        let src = dir.path().join("src");
        let dest = dir.path().join("dest");
        fs::create_dir_all(&dest).unwrap();
        write(&src.join("p1.bin"), &pattern(512, 11));
        write(&src.join("p2.bin"), &pattern(512, 12));
        write(&src.join("q.bin"), &pattern(512, 13));
        let mut p_request = TransferRequest::new(
            TransferKind::Copy,
            vec![src.join("p1.bin"), src.join("p2.bin")],
            dest.clone(),
        );
        p_request.options.priority = 5;
        p_request.options.max_attempts = 1;
        p_request.options.fault = Some(TransferFault::DestinationLost);
        let p = service
            .create_job(&auth, p_request, 1_982_300_000)
            .unwrap()
            .id();
        configure_keys(&service, p, vec!["sim:device-p".into()]);
        let q = create_copy(
            &service,
            &auth,
            vec![src.join("q.bin")],
            &dest,
            5,
            1_982_300_001,
        );
        configure_keys(&service, q, vec!["sim:device-q".into()]);
        service.start_job(&auth, p, 1_982_300_002).unwrap();
        let paused = wait(&service, &auth, p);
        assert_eq!(paused.state(), TransferJobState::Paused);
        assert_eq!(paused.record.reason.as_deref(), Some("destination_lost"));
        service.start_job(&auth, q, 1_982_300_003).unwrap();
        let q_done = wait(&service, &auth, q);
        assert_eq!(q_done.state(), TransferJobState::Completed);
        assert_eq!(fs::read(dest.join("q.bin")).unwrap(), pattern(512, 13));
        std::thread::sleep(Duration::from_millis(60));
        let still_paused = service.get_job(&auth, p).unwrap().unwrap();
        assert_eq!(
            still_paused.state(),
            TransferJobState::Paused,
            "paused work must not auto-restart"
        );
        let mut record = service.load_record(p).unwrap().unwrap();
        record.options.fault = None;
        service.save_record(&mut record).unwrap();
        service.resume_job(&auth, p, 1_982_300_004).unwrap();
        let p_done = wait(&service, &auth, p);
        assert_eq!(
            p_done.state(),
            TransferJobState::Completed,
            "{:?}",
            p_done.grouped_exceptions()
        );
        assert_eq!(fs::read(dest.join("p1.bin")).unwrap(), pattern(512, 11));
        assert_eq!(fs::read(dest.join("p2.bin")).unwrap(), pattern(512, 12));
    }

    #[test]
    fn user_paused_job_releases_capacity_and_resumes_once_without_recopy() {
        let _guard = hook_test_lock();
        let _reset = ResetCoreUx3Hooks;
        let (dir, service, auth) = fixture();
        service.set_dispatch_limits_for_test(1, 1);
        let src = dir.path().join("src");
        let dest = dir.path().join("dest");
        fs::create_dir_all(&dest).unwrap();
        write(&src.join("r1.bin"), &pattern(1024, 21));
        write(&src.join("r2.bin"), &pattern(1024, 22));
        write(&src.join("s.bin"), &pattern(512, 23));
        let r = create_copy(
            &service,
            &auth,
            vec![src.join("r1.bin"), src.join("r2.bin")],
            &dest,
            5,
            1_982_310_000,
        );
        let s = create_copy(
            &service,
            &auth,
            vec![src.join("s.bin")],
            &dest,
            5,
            1_982_310_001,
        );
        let order = Arc::new(Mutex::new(Vec::new()));
        let gate = Arc::new(HookGate::new());
        let gate_target = dest.join("r1.bin");
        rc_core::ops::set_publication_hook_for_test(Some(publish_recorder(
            &order,
            &dest,
            Some((gate_target.clone(), gate.clone())),
        )));
        service.start_job(&auth, r, 1_982_310_002).unwrap();
        assert!(gate.wait_entered(Duration::from_secs(5)));
        service.pause_job(&auth, r, 1_982_310_003).unwrap();
        gate.release();
        let paused = wait(&service, &auth, r);
        assert_eq!(paused.state(), TransferJobState::Paused);
        assert!(
            dest.join("r1.bin").exists(),
            "current file finishes publication before pause"
        );
        assert!(
            !dest.join("r2.bin").exists(),
            "next file must not start while paused"
        );
        service.start_job(&auth, s, 1_982_310_004).unwrap();
        let s_done = wait(&service, &auth, s);
        assert_eq!(s_done.state(), TransferJobState::Completed);
        std::thread::sleep(Duration::from_millis(60));
        assert_eq!(
            service.get_job(&auth, r).unwrap().unwrap().state(),
            TransferJobState::Paused
        );
        service.resume_job(&auth, r, 1_982_310_005).unwrap();
        let resumed = wait(&service, &auth, r);
        assert_eq!(
            resumed.state(),
            TransferJobState::Completed,
            "{:?}",
            resumed.grouped_exceptions()
        );
        assert_eq!(resumed.succeeded_items, 2);
        let observed = names(&order);
        assert_eq!(
            observed.iter().filter(|name| *name == "r1.bin").count(),
            1,
            "{observed:?}"
        );
        assert_eq!(
            observed.iter().filter(|name| *name == "r2.bin").count(),
            1,
            "{observed:?}"
        );
        assert_eq!(fs::read(dest.join("r1.bin")).unwrap(), pattern(1024, 21));
        assert_eq!(fs::read(dest.join("r2.bin")).unwrap(), pattern(1024, 22));
    }

    #[test]
    fn fairness_bounds_starvation_under_continuous_urgent_arrivals() {
        let _guard = hook_test_lock();
        let _reset = ResetCoreUx3Hooks;
        let (dir, service, auth) = fixture();
        service.set_dispatch_limits_for_test(1, 1);
        let src = dir.path().join("src");
        let dest = dir.path().join("dest");
        fs::create_dir_all(&dest).unwrap();
        write(&src.join("lowfair.bin"), &pattern(128, 31));
        write(&src.join("blockfair.bin"), &pattern(128, 32));
        let low = create_copy(
            &service,
            &auth,
            vec![src.join("lowfair.bin")],
            &dest,
            0,
            1_982_400_000,
        );
        let blocker = create_copy(
            &service,
            &auth,
            vec![src.join("blockfair.bin")],
            &dest,
            9,
            1_982_400_001,
        );
        let mut urgent = Vec::new();
        for index in 0..30 {
            let name = format!("urgent-{index:02}.bin");
            write(&src.join(&name), &pattern(128, index as u8 + 40));
            urgent.push(create_copy(
                &service,
                &auth,
                vec![src.join(&name)],
                &dest,
                9,
                1_982_400_100 + index,
            ));
        }
        let order = Arc::new(Mutex::new(Vec::new()));
        let gate = Arc::new(HookGate::new());
        let gate_target = dest.join("blockfair.bin");
        rc_core::ops::set_publication_hook_for_test(Some(publish_recorder(
            &order,
            &dest,
            Some((gate_target.clone(), gate.clone())),
        )));
        service.start_job(&auth, blocker, 1_982_500_000).unwrap();
        assert!(gate.wait_entered(Duration::from_secs(5)));
        service.start_job(&auth, low, 1_982_500_001).unwrap();
        for (index, id) in urgent.iter().enumerate() {
            service
                .start_job(&auth, *id, 1_982_500_100 + index as i64)
                .unwrap();
        }
        gate.release();
        let low_done = wait(&service, &auth, low);
        assert_eq!(
            low_done.state(),
            TransferJobState::Completed,
            "{:?}",
            low_done.grouped_exceptions()
        );
        for id in urgent.iter().chain(std::iter::once(&blocker)) {
            let done = wait(&service, &auth, *id);
            assert_eq!(
                done.state(),
                TransferJobState::Completed,
                "{:?}",
                done.grouped_exceptions()
            );
        }
        let observed = names(&order);
        assert_eq!(observed.len(), 32, "{observed:?}");
        assert_eq!(observed[0], "blockfair.bin");
        let low_index = observed
            .iter()
            .position(|name| name == "lowfair.bin")
            .expect("low job completed");
        assert_eq!(
            low_index, 18,
            "after 18 higher-priority dispatches (17 published, one yielded at its boundary) priority 0 reaches effective 9 and the older low job wins the tie: {observed:?}"
        );
        assert!(
            low_index <= 19,
            "fairness bound: at most 18 higher-priority dispatches"
        );
        assert!(
            observed[1..low_index]
                .iter()
                .all(|name| name.starts_with("urgent-"))
        );
        assert!(
            observed[low_index + 1..]
                .iter()
                .all(|name| name.starts_with("urgent-"))
        );
    }

    #[test]
    fn live_rate_limit_lowering_raising_removal_pacing_and_restart_persistence() {
        let (dir, service, auth) = fixture();
        service.set_dispatch_limits_for_test(1, 1);
        let src = dir.path().join("src");
        let dest = dir.path().join("dest");
        fs::create_dir_all(&dest).unwrap();
        // Lowering: start faster, then lower live and observe the remaining bytes slow down.
        let lower_src = src.join("lower.bin");
        write(&lower_src, &pattern(256 * 1024, 51));
        let mut request =
            TransferRequest::new(TransferKind::Copy, vec![lower_src.clone()], dest.clone());
        request.options.max_attempts = 1;
        request.options.buffer_size = 32 * 1024;
        request.options.rate_limit_bytes_per_sec = Some(1024 * 1024);
        let lower = service
            .create_job(&auth, request, 1_982_600_000)
            .unwrap()
            .id();
        service.start_job(&auth, lower, 1_982_600_001).unwrap();
        wait_progress_bytes(&service, &auth, lower, 32 * 1024, Duration::from_secs(5));
        let started = Instant::now();
        service
            .set_rate_limit(&auth, lower, Some(128 * 1024), 1_982_600_002)
            .unwrap();
        let live = service.load_record(lower).unwrap().unwrap();
        assert_eq!(live.options.rate_limit_bytes_per_sec, Some(128 * 1024));
        assert_eq!(
            live.effective.rate_limit(),
            Some(Some(128 * 1024)),
            "live effective setting follows edit"
        );
        let lowered = wait(&service, &auth, lower);
        let elapsed = started.elapsed();
        assert_eq!(
            lowered.state(),
            TransferJobState::Completed,
            "{:?}",
            lowered.grouped_exceptions()
        );
        assert!(
            elapsed >= Duration::from_millis(800),
            "lowering must throttle live pacing: {elapsed:?}"
        );
        assert_eq!(
            fs::read(dest.join("lower.bin")).unwrap(),
            pattern(256 * 1024, 51)
        );
        // Persisted requested and effective settings survive reopening the profile.
        let reopened = reopen_service(&dir);
        let persisted = reopened.load_record(lower).unwrap().unwrap();
        assert_eq!(persisted.options.rate_limit_bytes_per_sec, Some(128 * 1024));
        assert_eq!(persisted.effective.rate_limit(), Some(Some(128 * 1024)));
        // Raising: start slow, then raise live; the rest must finish much sooner than old limit.
        let raise_src = src.join("raise.bin");
        write(&raise_src, &pattern(512 * 1024, 52));
        let mut request =
            TransferRequest::new(TransferKind::Copy, vec![raise_src.clone()], dest.clone());
        request.options.max_attempts = 1;
        request.options.buffer_size = 16 * 1024;
        request.options.rate_limit_bytes_per_sec = Some(128 * 1024);
        let raise = service
            .create_job(&auth, request, 1_982_600_010)
            .unwrap()
            .id();
        service.start_job(&auth, raise, 1_982_600_011).unwrap();
        wait_progress_bytes(&service, &auth, raise, 16 * 1024, Duration::from_secs(5));
        let started = Instant::now();
        service
            .set_rate_limit(&auth, raise, Some(8 * 1024 * 1024), 1_982_600_012)
            .unwrap();
        let raised = wait(&service, &auth, raise);
        let elapsed = started.elapsed();
        assert_eq!(
            raised.state(),
            TransferJobState::Completed,
            "{:?}",
            raised.grouped_exceptions()
        );
        assert!(
            elapsed < Duration::from_secs(2),
            "raising must release pacing promptly: {elapsed:?}"
        );
        assert_eq!(
            fs::read(dest.join("raise.bin")).unwrap(),
            pattern(512 * 1024, 52)
        );
        // Removing: start throttled, then remove the limit; remainder finishes promptly.
        let remove_src = src.join("remove.bin");
        write(&remove_src, &pattern(512 * 1024, 53));
        let mut request =
            TransferRequest::new(TransferKind::Copy, vec![remove_src.clone()], dest.clone());
        request.options.max_attempts = 1;
        request.options.buffer_size = 16 * 1024;
        request.options.rate_limit_bytes_per_sec = Some(128 * 1024);
        let remove = service
            .create_job(&auth, request, 1_982_600_020)
            .unwrap()
            .id();
        service.start_job(&auth, remove, 1_982_600_021).unwrap();
        wait_progress_bytes(&service, &auth, remove, 16 * 1024, Duration::from_secs(5));
        let started = Instant::now();
        service
            .set_rate_limit(&auth, remove, None, 1_982_600_022)
            .unwrap();
        let removed = wait(&service, &auth, remove);
        let elapsed = started.elapsed();
        assert_eq!(
            removed.state(),
            TransferJobState::Completed,
            "{:?}",
            removed.grouped_exceptions()
        );
        assert!(
            elapsed < Duration::from_secs(2),
            "removing limit must release pacing promptly: {elapsed:?}"
        );
        let record = service.load_record(remove).unwrap().unwrap();
        assert_eq!(record.options.rate_limit_bytes_per_sec, None);
        assert_eq!(record.effective.rate_limit(), Some(None));
        // Many small files under a throttle: removing the limit mid-job speeds the rest.
        let small_dest = dir.path().join("small-dest");
        fs::create_dir_all(&small_dest).unwrap();
        let mut small_sources = Vec::new();
        for index in 0..100 {
            let path = src.join(format!("small-{index:03}.bin"));
            write(&path, &pattern(4096, index as u8));
            small_sources.push(path);
        }
        let mut request =
            TransferRequest::new(TransferKind::Copy, small_sources, small_dest.clone());
        request.options.max_attempts = 1;
        request.options.rate_limit_bytes_per_sec = Some(32 * 1024);
        let small = service
            .create_job(&auth, request, 1_982_600_030)
            .unwrap()
            .id();
        service.start_job(&auth, small, 1_982_600_031).unwrap();
        let deadline = Instant::now() + Duration::from_secs(8);
        loop {
            let count = fs::read_dir(&small_dest)
                .unwrap()
                .filter_map(Result::ok)
                .count();
            if count >= 5 {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "small files should start publishing under throttle"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        let started = Instant::now();
        service
            .set_rate_limit(&auth, small, None, 1_982_600_032)
            .unwrap();
        let small_done = wait(&service, &auth, small);
        let elapsed = started.elapsed();
        assert_eq!(
            small_done.state(),
            TransferJobState::Completed,
            "{:?}",
            small_done.grouped_exceptions()
        );
        assert!(
            elapsed < Duration::from_secs(5),
            "removing throttle should finish remaining small files promptly: {elapsed:?}"
        );
        assert_eq!(
            fs::read_dir(&small_dest)
                .unwrap()
                .filter_map(Result::ok)
                .count(),
            100
        );
    }

    #[test]
    fn pause_and_stop_stay_responsive_during_throttled_transfer() {
        let (dir, service, auth) = fixture();
        service.set_dispatch_limits_for_test(1, 1);
        let src = dir.path().join("src");
        let dest = dir.path().join("dest");
        let stop_dest = dir.path().join("stop-dest");
        fs::create_dir_all(&dest).unwrap();
        fs::create_dir_all(&stop_dest).unwrap();
        let pause_src = src.join("pause.bin");
        write(&pause_src, &pattern(1024 * 1024, 61));
        let mut request =
            TransferRequest::new(TransferKind::Copy, vec![pause_src.clone()], dest.clone());
        request.options.max_attempts = 1;
        request.options.buffer_size = 16 * 1024;
        request.options.rate_limit_bytes_per_sec = Some(64 * 1024);
        let pause_id = service
            .create_job(&auth, request, 1_982_700_000)
            .unwrap()
            .id();
        service.start_job(&auth, pause_id, 1_982_700_001).unwrap();
        wait_progress_bytes(&service, &auth, pause_id, 16 * 1024, Duration::from_secs(6));
        let started = Instant::now();
        service.pause_job(&auth, pause_id, 1_982_700_002).unwrap();
        let paused = wait(&service, &auth, pause_id);
        let elapsed = started.elapsed();
        assert_eq!(paused.state(), TransferJobState::Paused);
        assert!(
            elapsed < Duration::from_millis(1200),
            "pause bound: {elapsed:?}"
        );
        assert!(
            !dest.join("pause.bin").exists(),
            "paused before publication"
        );
        service
            .set_rate_limit(&auth, pause_id, None, 1_982_700_003)
            .unwrap();
        service.resume_job(&auth, pause_id, 1_982_700_004).unwrap();
        let resumed = wait(&service, &auth, pause_id);
        assert_eq!(
            resumed.state(),
            TransferJobState::Completed,
            "{:?}",
            resumed.grouped_exceptions()
        );
        assert_eq!(
            fs::read(dest.join("pause.bin")).unwrap(),
            pattern(1024 * 1024, 61)
        );
        let stop_src = src.join("stop.bin");
        write(&stop_src, &pattern(1024 * 1024, 62));
        let mut request = TransferRequest::new(
            TransferKind::Copy,
            vec![stop_src.clone()],
            stop_dest.clone(),
        );
        request.options.max_attempts = 1;
        request.options.buffer_size = 16 * 1024;
        request.options.rate_limit_bytes_per_sec = Some(64 * 1024);
        let stop_id = service
            .create_job(&auth, request, 1_982_700_010)
            .unwrap()
            .id();
        service.start_job(&auth, stop_id, 1_982_700_011).unwrap();
        wait_progress_bytes(&service, &auth, stop_id, 16 * 1024, Duration::from_secs(6));
        let started = Instant::now();
        service.request_stop(&auth, stop_id, 1_982_700_012).unwrap();
        let stopped = wait(&service, &auth, stop_id);
        let elapsed = started.elapsed();
        assert_eq!(stopped.state(), TransferJobState::Stopped);
        assert!(
            elapsed < Duration::from_millis(1200),
            "stop bound: {elapsed:?}"
        );
        assert!(!stop_dest.join("stop.bin").exists());
        assert_no_temp_files(&stop_dest);
    }

    #[test]
    fn planning_cancellation_between_entries_and_during_slow_enumeration_creates_no_job() {
        let _guard = hook_test_lock();
        let _reset = ResetCoreUx3Hooks;
        let (dir, service, auth) = fixture();
        let source_dir = dir.path().join("many");
        let dest = dir.path().join("dest");
        fs::create_dir_all(&source_dir).unwrap();
        fs::create_dir_all(&dest).unwrap();
        for index in 0..200 {
            write(&source_dir.join(format!("file-{index:03}.txt")), b"x");
        }
        let request =
            TransferRequest::new(TransferKind::Copy, vec![source_dir.clone()], dest.clone());
        let cancel = CancelToken::new();
        let cancel_for_hook = cancel.clone();
        let seen = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let seen_hook = seen.clone();
        set_planning_entry_hook_for_test(Some(Arc::new(move |_dir| {
            if seen_hook.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 4 {
                cancel_for_hook.cancel();
            }
        })));
        let error = service
            .create_job_cancellable(&auth, request, 1_982_800_000, &cancel)
            .unwrap_err();
        assert_eq!(error.code(), "transfer_cancelled");
        assert!(seen.load(std::sync::atomic::Ordering::SeqCst) >= 5);
        assert!(
            service.list_jobs(&auth).unwrap().is_empty(),
            "cancelled planning must not persist a job"
        );
        assert_eq!(fs::read_dir(&dest).unwrap().count(), 0);
        set_planning_entry_hook_for_test(None);
        // Slow OS enumeration/delay: cancellation returns promptly without waiting the delay.
        let slow_source = dir.path().join("slow-single.bin");
        write(&slow_source, b"slow");
        set_planning_delay_for_test(Some((dir.path().to_path_buf(), Duration::from_millis(900))));
        let cancel = CancelToken::new();
        let cancel_thread = cancel.clone();
        let service_thread = service.clone();
        let auth_thread = auth.clone();
        let now = 1_982_800_001;
        let dest_thread = dest.clone();
        let handle = std::thread::spawn(move || {
            let request = TransferRequest::new(TransferKind::Copy, vec![slow_source], dest_thread);
            service_thread.create_job_cancellable(&auth_thread, request, now, &cancel_thread)
        });
        std::thread::sleep(Duration::from_millis(60));
        let started = Instant::now();
        cancel.cancel();
        let result = handle.join().unwrap();
        let elapsed = started.elapsed();
        assert_eq!(result.unwrap_err().code(), "transfer_cancelled");
        assert!(
            elapsed < Duration::from_millis(400),
            "cancel during slow planning: {elapsed:?}"
        );
        assert!(service.list_jobs(&auth).unwrap().is_empty());
        assert_eq!(fs::read_dir(&dest).unwrap().count(), 0);
    }

    #[test]
    fn wait_for_job_timeout_reports_capacity_pressure_without_stopping_or_duplicating() {
        let _guard = hook_test_lock();
        let _reset = ResetCoreUx3Hooks;
        let (dir, service, auth) = fixture();
        service.set_dispatch_limits_for_test(1, 1);
        let src = dir.path().join("src");
        let dest = dir.path().join("dest");
        fs::create_dir_all(&dest).unwrap();
        write(&src.join("block.bin"), &pattern(512, 71));
        write(&src.join("waiting.bin"), &pattern(512, 72));
        let blocker = create_copy(
            &service,
            &auth,
            vec![src.join("block.bin")],
            &dest,
            9,
            1_982_900_000,
        );
        let waiting = create_copy(
            &service,
            &auth,
            vec![src.join("waiting.bin")],
            &dest,
            1,
            1_982_900_001,
        );
        let order = Arc::new(Mutex::new(Vec::new()));
        let gate = Arc::new(HookGate::new());
        let gate_target = dest.join("block.bin");
        rc_core::ops::set_publication_hook_for_test(Some(publish_recorder(
            &order,
            &dest,
            Some((gate_target.clone(), gate.clone())),
        )));
        service.start_job(&auth, blocker, 1_982_900_002).unwrap();
        assert!(gate.wait_entered(Duration::from_secs(5)));
        service.start_job(&auth, waiting, 1_982_900_003).unwrap();
        let outcome = service
            .wait_for_job_timeout(waiting, Duration::from_millis(80))
            .unwrap();
        match outcome {
            TransferWaitOutcome::TimedOut { job, still_active } => {
                assert!(still_active);
                assert_eq!(job.state(), TransferJobState::Queued);
                assert!(job.record.submitted);
            }
            other => panic!("expected timeout under capacity pressure, got {other:?}"),
        }
        assert_eq!(
            service.list_jobs(&auth).unwrap().len(),
            2,
            "timeout never duplicates jobs"
        );
        gate.release();
        assert_eq!(
            wait(&service, &auth, blocker).state(),
            TransferJobState::Completed
        );
        assert_eq!(
            wait(&service, &auth, waiting).state(),
            TransferJobState::Completed
        );
        let observed = names(&order);
        assert_eq!(
            observed.iter().filter(|name| *name == "block.bin").count(),
            1
        );
        assert_eq!(
            observed
                .iter()
                .filter(|name| *name == "waiting.bin")
                .count(),
            1
        );
    }

    #[test]
    fn reopen_during_active_work_does_not_steal_live_executor_and_simulated_interruption_recovers()
    {
        let _guard = hook_test_lock();
        let _reset = ResetCoreUx3Hooks;
        let (dir, service, auth) = fixture();
        service.set_dispatch_limits_for_test(1, 1);
        let src = dir.path().join("src");
        let dest = dir.path().join("dest");
        fs::create_dir_all(&dest).unwrap();
        write(&src.join("active1.bin"), &pattern(512, 81));
        write(&src.join("active2.bin"), &pattern(512, 82));
        let active = create_copy(
            &service,
            &auth,
            vec![src.join("active1.bin"), src.join("active2.bin")],
            &dest,
            5,
            1_983_000_000,
        );
        let order = Arc::new(Mutex::new(Vec::new()));
        let gate = Arc::new(HookGate::new());
        let gate_target = dest.join("active1.bin");
        rc_core::ops::set_publication_hook_for_test(Some(publish_recorder(
            &order,
            &dest,
            Some((gate_target.clone(), gate.clone())),
        )));
        service.start_job(&auth, active, 1_983_000_001).unwrap();
        assert!(gate.wait_entered(Duration::from_secs(5)));
        let second = reopen_service(&dir);
        let recovered = second.reconcile_startup(1_983_000_002).unwrap();
        assert!(
            recovered.is_empty(),
            "live worker in another instance must not be treated as crash"
        );
        let observed = second.get_job(&auth, active).unwrap().unwrap();
        assert_eq!(observed.state(), TransferJobState::Running);
        let lease = observed.record.executor.as_ref().expect("executor lease");
        assert_eq!(lease.instance_id, service.inner.instance_id);
        gate.release();
        let done = wait(&service, &auth, active);
        assert_eq!(
            done.state(),
            TransferJobState::Completed,
            "{:?}",
            done.grouped_exceptions()
        );
        assert_eq!(
            second.get_job(&auth, active).unwrap().unwrap().state(),
            TransferJobState::Completed
        );
        assert_eq!(
            fs::read(dest.join("active1.bin")).unwrap(),
            pattern(512, 81)
        );
        assert_eq!(
            fs::read(dest.join("active2.bin")).unwrap(),
            pattern(512, 82)
        );
        // Simulated interruption while active: reopen reconciles to Paused(interrupted), resume once.
        let crash_sources: Vec<PathBuf> = (0..4)
            .map(|index| {
                let path = src.join(format!("crash-{index}.bin"));
                write(&path, &pattern(128 * 1024, 90 + index as u8));
                path
            })
            .collect();
        let mut request = TransferRequest::new(TransferKind::Copy, crash_sources, dest.clone());
        request.options.max_attempts = 1;
        request.options.buffer_size = 16 * 1024;
        request.options.rate_limit_bytes_per_sec = Some(256 * 1024);
        let crash_job = service
            .create_job(&auth, request, 1_983_000_010)
            .unwrap()
            .id();
        service.start_job(&auth, crash_job, 1_983_000_011).unwrap();
        wait_progress_bytes(
            &service,
            &auth,
            crash_job,
            16 * 1024,
            Duration::from_secs(5),
        );
        service.simulate_crash_for_test();
        let third = reopen_service(&dir);
        let recovered = third.reconcile_startup(1_983_000_020).unwrap();
        assert!(recovered.iter().any(|job| job.id() == crash_job));
        let paused = third.get_job(&auth, crash_job).unwrap().unwrap();
        assert_eq!(paused.state(), TransferJobState::Paused);
        assert_eq!(paused.record.reason.as_deref(), Some("interrupted"));
        for index in 0..4 {
            assert!(!dest.join(format!("crash-{index}.bin")).exists());
        }
        third.resume_job(&auth, crash_job, 1_983_000_021).unwrap();
        let resumed = wait(&third, &auth, crash_job);
        assert_eq!(
            resumed.state(),
            TransferJobState::Completed,
            "{:?}",
            resumed.grouped_exceptions()
        );
        for index in 0..4 {
            assert_eq!(
                fs::read(dest.join(format!("crash-{index}.bin"))).unwrap(),
                pattern(128 * 1024, 90 + index as u8)
            );
        }
        assert_no_temp_files(&dest);
    }

    #[test]
    fn planned_job_never_auto_starts_and_stop_while_queued_prevents_copy_after_capacity_frees() {
        let _guard = hook_test_lock();
        let _reset = ResetCoreUx3Hooks;
        let (dir, service, auth) = fixture();
        service.set_dispatch_limits_for_test(1, 1);
        let src = dir.path().join("src");
        let dest = dir.path().join("dest");
        fs::create_dir_all(&dest).unwrap();
        for name in ["block.bin", "planned.bin", "queued.bin"] {
            write(&src.join(name), &pattern(256, name.len() as u8));
        }
        let planned = create_copy(
            &service,
            &auth,
            vec![src.join("planned.bin")],
            &dest,
            9,
            1_982_950_000,
        );
        let blocker = create_copy(
            &service,
            &auth,
            vec![src.join("block.bin")],
            &dest,
            9,
            1_982_950_001,
        );
        let queued = create_copy(
            &service,
            &auth,
            vec![src.join("queued.bin")],
            &dest,
            9,
            1_982_950_002,
        );
        let order = Arc::new(Mutex::new(Vec::new()));
        let gate = Arc::new(HookGate::new());
        let gate_target = dest.join("block.bin");
        rc_core::ops::set_publication_hook_for_test(Some(publish_recorder(
            &order,
            &dest,
            Some((gate_target.clone(), gate.clone())),
        )));
        service.start_job(&auth, blocker, 1_982_950_003).unwrap();
        assert!(gate.wait_entered(Duration::from_secs(5)));
        let submitted = service.start_job(&auth, queued, 1_982_950_004).unwrap();
        assert_eq!(submitted.state(), TransferJobState::Queued);
        assert!(submitted.record.submitted);
        service.request_stop(&auth, queued, 1_982_950_005).unwrap();
        assert_eq!(
            service.get_job(&auth, queued).unwrap().unwrap().state(),
            TransferJobState::Stopped
        );
        gate.release();
        assert_eq!(
            wait(&service, &auth, blocker).state(),
            TransferJobState::Completed
        );
        std::thread::sleep(Duration::from_millis(80));
        let planned_now = service.get_job(&auth, planned).unwrap().unwrap();
        assert_eq!(planned_now.state(), TransferJobState::Queued);
        assert!(
            !planned_now.record.submitted,
            "planned preview must never start from free capacity"
        );
        assert!(!dest.join("planned.bin").exists());
        let queued_now = service.get_job(&auth, queued).unwrap().unwrap();
        assert_eq!(queued_now.state(), TransferJobState::Stopped);
        assert!(!dest.join("queued.bin").exists());
        assert_eq!(names(&order), vec!["block.bin"]);
        // Explicit submission still works afterwards exactly once.
        service.start_job(&auth, planned, 1_982_950_006).unwrap();
        let planned_done = wait(&service, &auth, planned);
        assert_eq!(
            planned_done.state(),
            TransferJobState::Completed,
            "{:?}",
            planned_done.grouped_exceptions()
        );
        assert_eq!(
            fs::read(dest.join("planned.bin")).unwrap(),
            pattern(256, "planned.bin".len() as u8)
        );
        assert_eq!(names(&order), vec!["block.bin", "planned.bin"]);
    }

    #[test]
    #[ignore = "manual disposable benchmark: same-volume dispatch throughput"]
    fn benchmark_dispatch_same_volume_disposable() {
        for (label, global, resource) in [
            ("default_bounded", 2usize, 1usize),
            ("legacy_unbounded_equiv", 64usize, 64usize),
        ] {
            let (dir, service, auth) = fixture();
            service.set_dispatch_limits_for_test(global, resource);
            let src = dir.path().join("src");
            let dest = dir.path().join("dest");
            fs::create_dir_all(&dest).unwrap();
            for index in 0..2 {
                write(
                    &src.join(format!("job-{index}.bin")),
                    &vec![index as u8; 32 * 1024 * 1024],
                );
            }
            let a = create_copy(
                &service,
                &auth,
                vec![src.join("job-0.bin")],
                &dest,
                5,
                1_990_100_000,
            );
            let b = create_copy(
                &service,
                &auth,
                vec![src.join("job-1.bin")],
                &dest,
                5,
                1_990_100_001,
            );
            let started = Instant::now();
            service.start_job(&auth, a, 1_990_100_002).unwrap();
            service.start_job(&auth, b, 1_990_100_003).unwrap();
            assert_eq!(
                wait(&service, &auth, a).state(),
                TransferJobState::Completed
            );
            assert_eq!(
                wait(&service, &auth, b).state(),
                TransferJobState::Completed
            );
            let elapsed = started.elapsed().as_secs_f64();
            eprintln!(
                "BENCH dispatch_same_volume label={label} two_32MiB_jobs={:.3}s={:.1}MiB/s global={global} resource={resource}",
                elapsed,
                64.0 / elapsed
            );
        }
    }

    #[test]
    fn stale_saves_are_rejected_and_live_edits_are_not_lost_or_resurrect_completed_work() {
        let (dir, service, auth) = fixture();
        service.set_dispatch_limits_for_test(1, 1);
        let src = dir.path().join("src");
        let dest = dir.path().join("dest");
        fs::create_dir_all(&dest).unwrap();
        let mut sources = Vec::new();
        for index in 0..3 {
            let path = src.join(format!("edit-{index}.bin"));
            write(&path, &pattern(64 * 1024, 100 + index as u8));
            sources.push(path);
        }
        let mut request = TransferRequest::new(TransferKind::Copy, sources, dest.clone());
        request.options.priority = 1;
        request.options.rate_limit_bytes_per_sec = Some(512 * 1024);
        request.options.max_attempts = 1;
        request.options.buffer_size = 16 * 1024;
        let id = service
            .create_job(&auth, request, 1_982_980_000)
            .unwrap()
            .id();
        service.start_job(&auth, id, 1_982_980_001).unwrap();
        wait_progress_bytes(&service, &auth, id, 16 * 1024, Duration::from_secs(5));
        let stale = service.load_record(id).unwrap().unwrap();
        assert!(matches!(
            stale.state,
            TransferJobState::Running | TransferJobState::Queued
        ));
        // Interleave control edits while the worker is active.
        service.set_priority(&auth, id, 9, 1_982_980_002).unwrap();
        service
            .set_rate_limit(&auth, id, Some(1024 * 1024), 1_982_980_003)
            .unwrap();
        // A stale save loaded before the live edits must not regress revision or overwrite them.
        let mut stale_attempt = stale.clone();
        stale_attempt.options.priority = 0;
        stale_attempt.options.rate_limit_bytes_per_sec = None;
        stale_attempt.state = TransferJobState::Queued;
        let error = service.save_record(&mut stale_attempt).unwrap_err();
        assert_eq!(error.code(), "transfer_revision_conflict");
        let current = service.load_record(id).unwrap().unwrap();
        assert!(current.revision > stale.revision);
        assert_eq!(current.options.priority, 9);
        assert_eq!(current.options.rate_limit_bytes_per_sec, Some(1024 * 1024));
        assert_eq!(
            current.state, stale.state,
            "lost update must not change live state"
        );
        let done = wait(&service, &auth, id);
        assert_eq!(
            done.state(),
            TransferJobState::Completed,
            "{:?}",
            done.grouped_exceptions()
        );
        assert_eq!(done.record.options.priority, 9);
        assert_eq!(
            done.record.options.rate_limit_bytes_per_sec,
            Some(1024 * 1024)
        );
        assert_eq!(done.record.effective.priority, Some(9));
        assert_eq!(done.record.effective.rate_limit(), Some(Some(1024 * 1024)));
        let completed_revision = done.record.revision;
        // A stale copy of the completed record cannot resurrect the job as queued/running.
        let mut resurrection = done.record.clone();
        resurrection.revision = completed_revision.saturating_sub(1);
        resurrection.state = TransferJobState::Queued;
        resurrection.submitted = true;
        let error = service.save_record(&mut resurrection).unwrap_err();
        assert_eq!(error.code(), "transfer_revision_conflict");
        let after = service.get_job(&auth, id).unwrap().unwrap();
        assert_eq!(after.state(), TransferJobState::Completed);
        assert_eq!(after.record.revision, completed_revision);
        let jobs = service.list_jobs(&auth).unwrap();
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].record.state, TransferJobState::Completed);
    }
}

#[cfg(test)]
mod coreux4_bench {
    use super::super::{TransferEventHook, set_transfer_event_hook_for_test};
    use super::*;
    use rc_core::ops::{PublicationPoint, TransferOptions, copy as ops_copy};
    use std::collections::{HashMap, HashSet};
    use std::sync::{Arc, Condvar, Mutex};
    use std::time::{Duration, Instant};

    struct EventSink {
        started: Mutex<HashMap<u64, Instant>>,
        exited: Mutex<HashSet<u64>>,
        exit_cv: Condvar,
        exit_times: Mutex<HashMap<u64, Instant>>,
    }

    impl EventSink {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                started: Mutex::new(HashMap::new()),
                exited: Mutex::new(HashSet::new()),
                exit_cv: Condvar::new(),
                exit_times: Mutex::new(HashMap::new()),
            })
        }

        fn hook(sink: &Arc<Self>) -> TransferEventHook {
            let sink = sink.clone();
            Arc::new(move |event, id| match event {
                "worker_start" => {
                    sink.started
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .entry(id)
                        .or_insert_with(Instant::now);
                }
                "worker_exit" => {
                    sink.exit_times
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .insert(id, Instant::now());
                    sink.exited
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .insert(id);
                    sink.exit_cv.notify_all();
                }
                _ => {}
            })
        }

        fn wait_exit(&self, id: u64, timeout: Duration) -> bool {
            let deadline = Instant::now() + timeout;
            let mut guard = self.exited.lock().unwrap_or_else(|p| p.into_inner());
            while !guard.contains(&id) {
                let now = Instant::now();
                if now >= deadline {
                    return false;
                }
                let (next, _) = self
                    .exit_cv
                    .wait_timeout(guard, (deadline - now).min(Duration::from_millis(100)))
                    .unwrap_or_else(|p| p.into_inner());
                guard = next;
            }
            true
        }
    }

    struct HookReset;

    impl Drop for HookReset {
        fn drop(&mut self) {
            rc_core::ops::set_publication_hook_for_test(None);
            set_transfer_event_hook_for_test(None);
        }
    }

    fn flat_content(index: usize, size: usize) -> Vec<u8> {
        vec![(index % 251) as u8; size]
    }

    struct FlatWorkload {
        _root: tempfile::TempDir,
        sources: Vec<PathBuf>,
        file_count: usize,
        total_bytes: u64,
        verify: bool,
        label: String,
    }

    fn make_flat(file_count: usize, size: usize, verify: bool, label: &str) -> FlatWorkload {
        let root = tempfile::tempdir().unwrap();
        let src = root.path().join("src");
        fs::create_dir_all(&src).unwrap();
        let mut sources = Vec::with_capacity(file_count);
        for index in 0..file_count {
            let path = src.join(format!("f{index:05}.bin"));
            fs::write(&path, flat_content(index, size)).unwrap();
            sources.push(path);
        }
        FlatWorkload {
            _root: root,
            sources,
            file_count,
            total_bytes: (file_count * size) as u64,
            verify,
            label: label.to_string(),
        }
    }

    fn make_nested() -> FlatWorkload {
        let root = tempfile::tempdir().unwrap();
        let src = root.path().join("nested-src");
        fs::create_dir_all(&src).unwrap();
        let mut sources = Vec::new();
        let mut total_bytes = 0u64;
        let mut index = 0usize;
        for dir_index in 0..20 {
            let dir = src.join(format!("level-{}/sub-{}", dir_index % 4, dir_index));
            fs::create_dir_all(&dir).unwrap();
            for file_index in 0..50 {
                let size = match file_index % 4 {
                    0 => 0,
                    1 => 1,
                    2 => 128,
                    _ => 4096,
                };
                let path = dir.join(format!("nested-{file_index:03}.bin"));
                fs::write(&path, flat_content(index, size)).unwrap();
                sources.push(path);
                total_bytes += size as u64;
                index += 1;
            }
        }
        fs::create_dir_all(src.join("empty-dir")).unwrap();
        let entry_count = fs::read_dir(&src).unwrap().count();
        let _ = entry_count;
        // Queue copies the whole directory tree, including nested directories and the empty dir.
        let sources_for_job = vec![src];
        let file_count = index;
        FlatWorkload {
            _root: root,
            sources: sources_for_job,
            file_count,
            total_bytes,
            verify: false,
            label: "nested_mixed".into(),
        }
    }

    fn request_for(sources: Vec<PathBuf>, destination: &Path, verify: bool) -> TransferRequest {
        let mut request =
            TransferRequest::new(TransferKind::Copy, sources, destination.to_path_buf());
        request.options.overwrite = OverwriteMode::Fail;
        request.options.preserve_times = true;
        request.options.preserve_permissions = false;
        request.options.keep_symlinks = false;
        request.options.verify = verify;
        request.options.stop_on_error = false;
        request.options.priority = 5;
        request.options.max_attempts = 1;
        request.options.retry_backoff_ms = 0;
        request.options.rate_limit_bytes_per_sec = None;
        request.options.buffer_size = 64 * 1024;
        request
    }

    fn direct_transfer_options(verify: bool) -> TransferOptions {
        TransferOptions {
            overwrite: OverwriteMode::Fail,
            preserve_times: true,
            preserve_permissions: false,
            keep_symlinks: false,
            verify,
            buffer_size: 64 * 1024,
            ..Default::default()
        }
    }

    fn assert_flat_destination(workload: &FlatWorkload, dest: &Path, size: usize) {
        assert_eq!(
            fs::read_dir(dest).unwrap().filter_map(Result::ok).count(),
            workload.file_count
        );
        for (index, source) in workload.sources.iter().enumerate() {
            let name = source.file_name().unwrap();
            let target = dest.join(name);
            assert_eq!(fs::read(&target).unwrap(), flat_content(index, size));
        }
    }

    struct PublicationLog {
        first: Mutex<Option<Instant>>,
        last: Mutex<Option<Instant>>,
        seen: Mutex<HashSet<PathBuf>>,
        total: std::sync::atomic::AtomicUsize,
    }

    fn install_publication_log(
        scope: &Path,
    ) -> (Arc<PublicationLog>, rc_core::ops::PublicationHook) {
        let log = Arc::new(PublicationLog {
            first: Mutex::new(None),
            last: Mutex::new(None),
            seen: Mutex::new(HashSet::new()),
            total: std::sync::atomic::AtomicUsize::new(0),
        });
        let log_for_hook = log.clone();
        let scope = scope.to_path_buf();
        let hook: rc_core::ops::PublicationHook = Arc::new(move |point, path| {
            if point != PublicationPoint::AfterFinalExistenceCheck || !path.starts_with(&scope) {
                return;
            }
            let now = Instant::now();
            let mut first = log_for_hook.first.lock().unwrap_or_else(|p| p.into_inner());
            if first.is_none() {
                *first = Some(now);
            }
            *log_for_hook.last.lock().unwrap_or_else(|p| p.into_inner()) = Some(now);
            log_for_hook
                .seen
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .insert(path.to_path_buf());
            log_for_hook
                .total
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        });
        (log, hook)
    }

    fn ms(duration: Duration) -> f64 {
        duration.as_secs_f64() * 1000.0
    }

    #[allow(clippy::too_many_arguments)]
    fn print_metrics(
        scenario: &str,
        mode: &str,
        phase: &str,
        metrics: super::super::TransferOperationMetrics,
    ) {
        eprintln!(
            "BENCH4_METRICS scenario={scenario} mode={mode} phase={phase} reads={} writes={} commits={} read_lock_wait_ms={:.2} write_lock_wait_ms={:.2} records_decoded={} rows_decoded={} item_loads={} full_job_loads={} worker_starts={} yields={} boundary_checks={} job_list_calls={} job_summary_loads={} wait_poll_reads={}",
            metrics.db.reads,
            metrics.db.writes,
            metrics.db.commits,
            metrics.db.read_lock_wait_ns as f64 / 1e6,
            metrics.db.write_lock_wait_ns as f64 / 1e6,
            metrics.job_records_decoded,
            metrics.item_rows_decoded,
            metrics.item_loads,
            metrics.full_job_loads,
            metrics.worker_starts,
            metrics.yields,
            metrics.boundary_checks,
            metrics.job_list_calls,
            metrics.job_summary_loads,
            metrics.wait_poll_reads
        );
    }

    fn run_direct(workload: &FlatWorkload, size: usize) {
        let dest_root = tempfile::tempdir().unwrap();
        let dest = dest_root.path().join("dest");
        fs::create_dir_all(&dest).unwrap();
        let options = direct_transfer_options(workload.verify);
        let started = Instant::now();
        for source in &workload.sources {
            let target = dest.join(source.file_name().unwrap());
            ops_copy(source, &target, &options, &CancelToken::new(), None).unwrap();
        }
        let elapsed = started.elapsed();
        assert_flat_destination(workload, &dest, size);
        eprintln!(
            "BENCH4 scenario={} mode=direct files={} bytes={} verify={} total_ms={:.3} MiB_per_s={:.1}",
            workload.label,
            workload.file_count,
            workload.total_bytes,
            workload.verify,
            ms(elapsed),
            (workload.total_bytes as f64 / (1024.0 * 1024.0)) / elapsed.as_secs_f64()
        );
    }

    fn run_queue(workload: &FlatWorkload, mode: &str, size_for_flat_check: Option<usize>) {
        let _hook_reset = HookReset;
        let (dir, service, auth) = fixture();
        let dest = dir.path().join("bench-dest");
        fs::create_dir_all(&dest).unwrap();
        let sink = EventSink::new();
        set_transfer_event_hook_for_test(Some(EventSink::hook(&sink)));
        let (publication_log, publication_hook) = install_publication_log(&dest);
        rc_core::ops::set_publication_hook_for_test(Some(publication_hook));
        let request = request_for(workload.sources.clone(), &dest, workload.verify);
        service.reset_metrics_for_test();
        let create_started = Instant::now();
        let job = service.create_job(&auth, request, 1_995_000_000).unwrap();
        let create_elapsed = create_started.elapsed();
        let create_metrics = service.metrics_for_test();
        let id = job.id();
        service.reset_metrics_for_test();
        let submit_started = Instant::now();
        service.start_job(&auth, id, 1_995_000_001).unwrap();
        let submit_elapsed = submit_started.elapsed();
        let submit_end = Instant::now();
        let terminal_time;
        let wait_call_ms;
        let done = match mode {
            "none" => {
                wait_call_ms = 0.0;
                assert!(
                    sink.wait_exit(id, Duration::from_secs(240)),
                    "worker exit event"
                );
                terminal_time = *sink
                    .exit_times
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .get(&id)
                    .unwrap_or(&Instant::now());
                service.get_job(&auth, id).unwrap().unwrap()
            }
            "sync" => {
                let wait_started = Instant::now();
                let job = service.wait_for_job(id).unwrap();
                wait_call_ms = ms(wait_started.elapsed());
                terminal_time = Instant::now();
                job
            }
            "poll" => {
                wait_call_ms = 0.0;
                let mut polls = 0u32;
                loop {
                    polls += 1;
                    let jobs = service.list_jobs(&auth).unwrap();
                    if let Some(job) = jobs.into_iter().find(|job| job.id() == id)
                        && job.record.state.is_terminal()
                    {
                        terminal_time = Instant::now();
                        break job;
                    }
                    assert!(polls < 10_000, "poll loop bounded");
                    std::thread::sleep(Duration::from_millis(120));
                }
            }
            "manager" => {
                // Simulates the CORE.UX.4 manager refresh: cheap index, exact summary for the
                // active job, completed history reused without re-reading, exact detail once at
                // terminal reporting.
                wait_call_ms = 0.0;
                let mut polls = 0u32;
                let mut last_summary: Option<FileTransferJobSummary> = None;
                loop {
                    polls += 1;
                    let index = service.list_job_summary_index(&auth).unwrap();
                    let entry = index.into_iter().find(|entry| entry.id == id);
                    if let Some(entry) = entry
                        && entry.state.is_terminal()
                        && last_summary
                            .as_ref()
                            .is_some_and(|summary| summary.record.revision == entry.revision)
                    {
                        terminal_time = Instant::now();
                        let job = service.get_job(&auth, id).unwrap().unwrap();
                        break job;
                    }
                    if let Some(entry) = entry {
                        let summary = if entry.state.is_terminal() {
                            if let Some(previous) = last_summary.as_ref()
                                && previous.record.revision == entry.revision
                            {
                                previous.clone()
                            } else {
                                service.get_job_summary(&auth, entry.id).unwrap().unwrap()
                            }
                        } else {
                            service.get_job_summary(&auth, entry.id).unwrap().unwrap()
                        };
                        if entry.state.is_terminal() {
                            terminal_time = Instant::now();
                            let job = service.get_job(&auth, id).unwrap().unwrap();
                            break job;
                        }
                        last_summary = Some(summary);
                    }
                    assert!(polls < 10_000, "poll loop bounded");
                    std::thread::sleep(Duration::from_millis(120));
                }
            }
            other => panic!("unknown mode {other}"),
        };
        let metrics = service.metrics_for_test();
        let submit_end_to_terminal = terminal_time.saturating_duration_since(submit_end);
        assert_eq!(
            done.record.state,
            TransferJobState::Completed,
            "{:?}",
            done.grouped_exceptions()
        );
        assert_eq!(done.failed_items, 0);
        if workload.label == "nested_mixed" {
            // Nested directory jobs also have succeeded directory items; the exact file count
            // and byte total are asserted independently by walking the copied tree below.
            assert!(done.succeeded_items >= workload.file_count as u64);
        } else {
            assert_eq!(done.succeeded_items, workload.file_count as u64);
        }
        assert_eq!(
            publication_log
                .total
                .load(std::sync::atomic::Ordering::Relaxed),
            workload.file_count,
            "exactly one publication per source file (no duplicates)"
        );
        assert_eq!(
            publication_log
                .seen
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .len(),
            workload.file_count
        );
        if let Some(size) = size_for_flat_check {
            assert_flat_destination(workload, &dest, size);
            assert_no_temp_files(&dest);
        } else if workload.label == "large64" {
            assert_eq!(
                fs::read(
                    workload.sources[0]
                        .file_name()
                        .map(|n| dest.join(n))
                        .unwrap()
                )
                .unwrap()
                .len() as u64,
                workload.total_bytes
            );
            assert_no_temp_files(&dest);
        } else if workload.label == "nested_mixed" {
            let copied = dest.join("nested-src");
            assert!(copied.exists());
            let mut count = 0usize;
            fn walk(dir: &Path, count: &mut usize, bytes: &mut u64) {
                for entry in fs::read_dir(dir).unwrap().flatten() {
                    let path = entry.path();
                    if path.is_dir() {
                        walk(&path, count, bytes);
                    } else {
                        *count += 1;
                        *bytes += fs::metadata(&path).unwrap().len();
                    }
                }
            }
            let mut bytes = 0u64;
            walk(&copied, &mut count, &mut bytes);
            assert_eq!(count, workload.file_count);
            assert_eq!(bytes, workload.total_bytes);
            assert_no_temp_files(&copied);
        }
        let worker_started = *sink
            .started
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(&id)
            .unwrap_or(&submit_end);
        let first_pub = *publication_log
            .first
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let last_pub = *publication_log
            .last
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        eprintln!(
            "BENCH4 scenario={} mode={} files={} bytes={} verify={} total_ms={:.3} create_plan_persist_ms={:.3} submit_return_ms={:.3} queue_delay_ms={:.3} first_publish_ms={:.3} last_publish_ms={:.3} terminal_ms={:.3} wait_call_ms={:.1} MiB_per_s={:.2}",
            workload.label,
            mode,
            workload.file_count,
            workload.total_bytes,
            workload.verify,
            ms(terminal_time.saturating_duration_since(create_started)),
            ms(create_elapsed),
            ms(submit_elapsed),
            ms(worker_started.saturating_duration_since(submit_end)),
            ms(first_pub
                .unwrap_or(submit_end)
                .saturating_duration_since(submit_end)),
            ms(last_pub
                .unwrap_or(submit_end)
                .saturating_duration_since(submit_end)),
            ms(submit_end_to_terminal),
            wait_call_ms,
            (workload.total_bytes as f64 / (1024.0 * 1024.0))
                / submit_end_to_terminal.as_secs_f64().max(1e-9)
        );
        print_metrics(&workload.label, mode, "create", create_metrics);
        print_metrics(&workload.label, mode, "execution", metrics);
    }

    #[test]
    #[ignore = "manual disposable CORE.UX.4 benchmark harness; release-mode, warm-up and repetitions run externally"]
    fn benchmark_coreux4_instrumented_disposable() {
        let workload = std::env::var("RC_COREUX4_WORKLOAD").unwrap_or_else(|_| "small1000".into());
        let modes =
            std::env::var("RC_COREUX4_MODES").unwrap_or_else(|_| "direct,none,sync,poll".into());
        let modes: Vec<&str> = modes
            .split(',')
            .map(str::trim)
            .filter(|m| !m.is_empty())
            .collect();
        match workload.as_str() {
            "small1000" => {
                let wl = make_flat(1000, 4096, false, "small1000");
                for mode in modes {
                    if mode == "direct" {
                        run_direct(&wl, 4096);
                    } else {
                        run_queue(&wl, mode, Some(4096));
                    }
                }
            }
            "small10000" => {
                let wl = make_flat(10000, 4096, false, "small10000");
                for mode in modes {
                    if mode == "direct" {
                        run_direct(&wl, 4096);
                    } else {
                        run_queue(&wl, mode, Some(4096));
                    }
                }
            }
            "nested" => {
                let wl = make_nested();
                for mode in modes {
                    if mode == "direct" {
                        eprintln!(
                            "BENCH4 scenario=nested_mixed mode=direct skipped=nested_tree_comparison"
                        );
                    } else {
                        run_queue(&wl, mode, None);
                    }
                }
            }
            "large64" | "large64_verify" => {
                let verify = std::env::var("RC_COREUX4_VERIFY")
                    .map(|v| v == "1")
                    .unwrap_or(false);
                let label = if verify {
                    "large64_verify_on"
                } else {
                    "large64_verify_off"
                };
                let wl = make_flat(1, 64 * 1024 * 1024, verify, label);
                for mode in modes {
                    if mode == "direct" {
                        run_direct(&wl, 64 * 1024 * 1024);
                    } else {
                        run_queue(&wl, mode, None);
                    }
                }
            }
            other => panic!("unknown RC_COREUX4_WORKLOAD {other}"),
        }
    }
}

#[cfg(test)]
mod coreux4_dispatch_tests {
    use super::super::{
        set_dispatch_before_claim_hook_for_test, set_transfer_event_hook_for_test,
        set_worker_launch_failure_hook_for_test,
    };
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering as AtomicOrdering};
    use std::sync::{Arc, Condvar, Mutex};
    use std::time::{Duration, Instant};

    struct Gate {
        state: Mutex<(bool, bool)>,
        cv: Condvar,
    }

    impl Gate {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                state: Mutex::new((false, false)),
                cv: Condvar::new(),
            })
        }

        fn enter(&self) {
            let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
            state.0 = true;
            self.cv.notify_all();
            let deadline = Instant::now() + Duration::from_secs(10);
            while !state.1 {
                let now = Instant::now();
                if now >= deadline {
                    break;
                }
                let (guard, _) = self
                    .cv
                    .wait_timeout(state, (deadline - now).min(Duration::from_millis(50)))
                    .unwrap_or_else(|p| p.into_inner());
                state = guard;
            }
        }

        fn wait_entered(&self, timeout: Duration) -> bool {
            let deadline = Instant::now() + timeout;
            let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
            while !state.0 {
                let now = Instant::now();
                if now >= deadline {
                    return false;
                }
                let (guard, _) = self
                    .cv
                    .wait_timeout(state, (deadline - now).min(Duration::from_millis(50)))
                    .unwrap_or_else(|p| p.into_inner());
                state = guard;
            }
            true
        }

        fn release(&self) {
            self.state.lock().unwrap_or_else(|p| p.into_inner()).1 = true;
            self.cv.notify_all();
        }
    }

    struct ResetCoreUx4Hooks;

    impl Drop for ResetCoreUx4Hooks {
        fn drop(&mut self) {
            rc_core::ops::set_publication_hook_for_test(None);
            set_transfer_event_hook_for_test(None);
            set_dispatch_before_claim_hook_for_test(None);
            set_worker_launch_failure_hook_for_test(None);
        }
    }

    struct ConcurrencyTracker {
        live: AtomicUsize,
        max: AtomicUsize,
    }

    impl ConcurrencyTracker {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                live: AtomicUsize::new(0),
                max: AtomicUsize::new(0),
            })
        }

        fn hook(tracker: &Arc<Self>) -> super::super::TransferEventHook {
            let tracker = tracker.clone();
            Arc::new(move |event, _id| match event {
                "worker_start" => {
                    let live = tracker.live.fetch_add(1, AtomicOrdering::SeqCst) + 1;
                    tracker.max.fetch_max(live, AtomicOrdering::SeqCst);
                }
                "worker_exit" => {
                    tracker.live.fetch_sub(1, AtomicOrdering::SeqCst);
                }
                _ => {}
            })
        }
    }

    fn create_job_with_priority(
        service: &FileTransferService,
        auth: &RoutingAuthorization,
        sources: Vec<PathBuf>,
        destination: &Path,
        priority: u8,
        now: i64,
    ) -> u64 {
        let mut request =
            TransferRequest::new(TransferKind::Copy, sources, destination.to_path_buf());
        request.options.priority = priority;
        request.options.max_attempts = 1;
        request.options.retry_backoff_ms = 0;
        service.create_job(auth, request, now).unwrap().id()
    }

    fn set_bottleneck_keys(service: &FileTransferService, id: u64, keys: Vec<&str>) {
        let mut record = service.load_record(id).unwrap().unwrap();
        record.bottleneck_keys = keys.into_iter().map(str::to_string).collect();
        service.save_record(&mut record).unwrap();
    }

    #[test]
    fn dispatch_reservation_holds_global_and_shared_volume_capacity() {
        for (global_limit, resource_limit) in [(1usize, 1usize), (2usize, 1usize)] {
            let _guard = hook_test_lock();
            let _reset = ResetCoreUx4Hooks;
            let (dir, service, auth) = fixture();
            service.set_dispatch_limits_for_test(global_limit, resource_limit);
            let src = dir.path().join("src");
            let dest = dir.path().join("dest");
            fs::create_dir_all(&dest).unwrap();
            write(&src.join("a.bin"), b"AAAA");
            write(&src.join("b.bin"), b"BBBB");
            let a = create_job_with_priority(
                &service,
                &auth,
                vec![src.join("a.bin")],
                &dest,
                5,
                1_986_000_000,
            );
            let b = create_job_with_priority(
                &service,
                &auth,
                vec![src.join("b.bin")],
                &dest,
                5,
                1_986_000_001,
            );
            let gate = Gate::new();
            let fired = Arc::new(AtomicBool::new(false));
            let gate_hook = gate.clone();
            let fired_hook = fired.clone();
            set_dispatch_before_claim_hook_for_test(Some(Arc::new(move |id| {
                if id == a && !fired_hook.swap(true, AtomicOrdering::SeqCst) {
                    gate_hook.enter();
                }
            })));
            let tracker = ConcurrencyTracker::new();
            set_transfer_event_hook_for_test(Some(ConcurrencyTracker::hook(&tracker)));
            let service_a = service.clone();
            let auth_a = auth.clone();
            let start_a =
                std::thread::spawn(move || service_a.start_job(&auth_a, a, 1_986_000_010));
            assert!(
                gate.wait_entered(Duration::from_secs(5)),
                "A reserved before claim"
            );
            {
                let dispatch = service
                    .inner
                    .dispatch
                    .lock()
                    .unwrap_or_else(|p| p.into_inner());
                assert!(
                    dispatch.reserved.contains_key(&a),
                    "A holds an in-flight reservation"
                );
                assert!(
                    !dispatch.running.contains_key(&a),
                    "A is not registered running yet"
                );
                assert_eq!(
                    dispatch.active_count(),
                    1,
                    "reservation counts against capacity"
                );
            }
            assert_eq!(
                tracker.live.load(AtomicOrdering::SeqCst),
                0,
                "no worker launched yet"
            );
            // Submit B from a different thread while A is between selection and claim.
            let service_b = service.clone();
            let auth_b = auth.clone();
            let b_thread =
                std::thread::spawn(move || service_b.start_job(&auth_b, b, 1_986_000_011));
            let b_job = b_thread.join().unwrap().unwrap();
            assert_eq!(
                b_job.state(),
                TransferJobState::Queued,
                "B must wait for the reservation"
            );
            assert!(b_job.record.submitted);
            assert_eq!(
                tracker.max.load(AtomicOrdering::SeqCst),
                0,
                "cap held across in-flight claim"
            );
            {
                let dispatch = service
                    .inner
                    .dispatch
                    .lock()
                    .unwrap_or_else(|p| p.into_inner());
                assert!(dispatch.ready.contains_key(&b));
                assert_eq!(dispatch.active_count(), 1);
            }
            gate.release();
            start_a.join().unwrap().unwrap();
            let done_a = wait(&service, &auth, a);
            let done_b = wait(&service, &auth, b);
            assert_eq!(
                done_a.state(),
                TransferJobState::Completed,
                "{:?}",
                done_a.grouped_exceptions()
            );
            assert_eq!(
                done_b.state(),
                TransferJobState::Completed,
                "{:?}",
                done_b.grouped_exceptions()
            );
            assert_eq!(
                tracker.max.load(AtomicOrdering::SeqCst),
                1,
                "single shared-volume/global slot cap never exceeded ({global_limit},{resource_limit})"
            );
            assert_eq!(service.metrics_for_test().worker_starts, 2);
            assert_eq!(fs::read(dest.join("a.bin")).unwrap(), b"AAAA");
            assert_eq!(fs::read(dest.join("b.bin")).unwrap(), b"BBBB");
        }
    }

    #[test]
    fn dispatch_claim_priority_revision_race_requeues_and_runs_once() {
        let _guard = hook_test_lock();
        let _reset = ResetCoreUx4Hooks;
        let (dir, service, auth) = fixture();
        service.set_dispatch_limits_for_test(1, 1);
        let src = dir.path().join("src");
        let dest = dir.path().join("dest");
        fs::create_dir_all(&dest).unwrap();
        write(&src.join("race.bin"), b"RACE");
        let a = create_job_with_priority(
            &service,
            &auth,
            vec![src.join("race.bin")],
            &dest,
            5,
            1_986_100_000,
        );
        let fired = Arc::new(AtomicBool::new(false));
        let fired_hook = fired.clone();
        let service_hook = service.clone();
        let auth_hook = auth.clone();
        // The hook runs after reservation and after the dispatcher lock is released; a priority
        // edit here changes the persisted revision and exercises the claim-failure requeue path.
        set_dispatch_before_claim_hook_for_test(Some(Arc::new(move |id| {
            if id == a && !fired_hook.swap(true, AtomicOrdering::SeqCst) {
                service_hook
                    .set_priority(&auth_hook, a, 9, 1_986_100_001)
                    .unwrap();
            }
        })));
        service.start_job(&auth, a, 1_986_100_002).unwrap();
        assert!(fired.load(AtomicOrdering::SeqCst));
        let done = service
            .wait_for_job_timeout(a, Duration::from_secs(5))
            .unwrap();
        let done = match done {
            TransferWaitOutcome::Finished(job) => job,
            other => panic!("expected finished job, got {other:?}"),
        };
        assert_eq!(
            done.state(),
            TransferJobState::Completed,
            "{:?}",
            done.grouped_exceptions()
        );
        assert_eq!(
            done.record.options.priority, 9,
            "priority edit preserved across claim retry"
        );
        assert_eq!(done.record.effective.priority, Some(9));
        assert_eq!(done.succeeded_items, 1);
        assert_eq!(fs::read(dest.join("race.bin")).unwrap(), b"RACE");
        let metrics = service.metrics_for_test();
        assert_eq!(metrics.worker_starts, 1);
        assert_eq!(metrics.yields, 0);
        let dispatch = service
            .inner
            .dispatch
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        assert!(dispatch.reserved.is_empty());
        assert!(dispatch.running.is_empty());
        assert!(dispatch.ready.is_empty());
    }

    #[test]
    fn dispatch_claim_cancellation_releases_reservation_and_allows_next_job() {
        for stop_instead_of_pause in [false, true] {
            let _guard = hook_test_lock();
            let _reset = ResetCoreUx4Hooks;
            let (dir, service, auth) = fixture();
            service.set_dispatch_limits_for_test(1, 1);
            let src = dir.path().join("src");
            let dest = dir.path().join("dest");
            fs::create_dir_all(&dest).unwrap();
            write(&src.join("a.bin"), b"AAAA");
            write(&src.join("b.bin"), b"BBBB");
            let a = create_job_with_priority(
                &service,
                &auth,
                vec![src.join("a.bin")],
                &dest,
                5,
                1_986_200_000,
            );
            let b = create_job_with_priority(
                &service,
                &auth,
                vec![src.join("b.bin")],
                &dest,
                5,
                1_986_200_001,
            );
            let fired = Arc::new(AtomicBool::new(false));
            let fired_hook = fired.clone();
            let service_hook = service.clone();
            let auth_hook = auth.clone();
            set_dispatch_before_claim_hook_for_test(Some(Arc::new(move |id| {
                if id == a && !fired_hook.swap(true, AtomicOrdering::SeqCst) {
                    if stop_instead_of_pause {
                        service_hook
                            .request_stop(&auth_hook, a, 1_986_200_002)
                            .unwrap();
                    } else {
                        service_hook
                            .pause_job(&auth_hook, a, 1_986_200_002)
                            .unwrap();
                    }
                }
            })));
            let started = service.start_job(&auth, a, 1_986_200_003).unwrap();
            let expected_a = if stop_instead_of_pause {
                TransferJobState::Stopped
            } else {
                TransferJobState::Paused
            };
            assert_eq!(started.state(), expected_a);
            assert!(fired.load(AtomicOrdering::SeqCst));
            {
                let dispatch = service
                    .inner
                    .dispatch
                    .lock()
                    .unwrap_or_else(|p| p.into_inner());
                assert!(
                    dispatch.reserved.is_empty(),
                    "cancelled reservation released"
                );
                assert!(dispatch.running.is_empty());
            }
            service.start_job(&auth, b, 1_986_200_004).unwrap();
            let done_b = wait(&service, &auth, b);
            assert_eq!(
                done_b.state(),
                TransferJobState::Completed,
                "{:?}",
                done_b.grouped_exceptions()
            );
            assert_eq!(fs::read(dest.join("b.bin")).unwrap(), b"BBBB");
            assert!(!dest.join("a.bin").exists());
            assert_eq!(service.metrics_for_test().worker_starts, 1);
            if !stop_instead_of_pause {
                set_dispatch_before_claim_hook_for_test(None);
                service.resume_job(&auth, a, 1_986_200_005).unwrap();
                let done_a = wait(&service, &auth, a);
                assert_eq!(
                    done_a.state(),
                    TransferJobState::Completed,
                    "{:?}",
                    done_a.grouped_exceptions()
                );
                assert_eq!(fs::read(dest.join("a.bin")).unwrap(), b"AAAA");
            }
        }
    }

    #[test]
    fn worker_launch_failure_reverts_claim_and_gets_another_turn() {
        let _guard = hook_test_lock();
        let _reset = ResetCoreUx4Hooks;
        let (dir, service, auth) = fixture();
        service.set_dispatch_limits_for_test(1, 1);
        let src = dir.path().join("src");
        let dest = dir.path().join("dest");
        fs::create_dir_all(&dest).unwrap();
        write(&src.join("a.bin"), b"AAAA");
        write(&src.join("b.bin"), b"BBBB");
        let a = create_job_with_priority(
            &service,
            &auth,
            vec![src.join("a.bin")],
            &dest,
            5,
            1_986_300_000,
        );
        let fail_a_once = Arc::new(AtomicBool::new(true));
        let fail_a_hook = fail_a_once.clone();
        set_worker_launch_failure_hook_for_test(Some(Arc::new(move |id| {
            id == a && fail_a_hook.swap(false, AtomicOrdering::SeqCst)
        })));
        service.start_job(&auth, a, 1_986_300_001).unwrap();
        let done_a = service.wait_for_job(a).unwrap();
        assert_eq!(
            done_a.state(),
            TransferJobState::Completed,
            "{:?}",
            done_a.grouped_exceptions()
        );
        assert_eq!(done_a.record.executor, None);
        assert_eq!(fs::read(dest.join("a.bin")).unwrap(), b"AAAA");
        assert_eq!(service.metrics_for_test().worker_starts, 1);
        // Persistent launch failure must not leave Running-without-executor or lose the job;
        // clearing the hook and triggering dispatch lets it run once.
        let b = create_job_with_priority(
            &service,
            &auth,
            vec![src.join("b.bin")],
            &dest,
            5,
            1_986_300_010,
        );
        let attempts = Arc::new(AtomicUsize::new(0));
        let attempts_hook = attempts.clone();
        set_worker_launch_failure_hook_for_test(Some(Arc::new(move |id| {
            if id == b {
                attempts_hook.fetch_add(1, AtomicOrdering::SeqCst);
                true
            } else {
                false
            }
        })));
        let queued = service.start_job(&auth, b, 1_986_300_011).unwrap();
        assert_eq!(queued.state(), TransferJobState::Queued);
        assert!(queued.record.submitted);
        assert_eq!(queued.record.executor, None);
        assert!(attempts.load(AtomicOrdering::SeqCst) > 0);
        assert!(attempts.load(AtomicOrdering::SeqCst) <= 64);
        {
            let dispatch = service
                .inner
                .dispatch
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            assert!(dispatch.running.is_empty());
            assert!(dispatch.reserved.is_empty());
            assert!(dispatch.ready.contains_key(&b));
        }
        assert!(!dest.join("b.bin").exists());
        set_worker_launch_failure_hook_for_test(None);
        service.set_priority(&auth, b, 5, 1_986_300_012).unwrap();
        let done_b = service.wait_for_job(b).unwrap();
        assert_eq!(
            done_b.state(),
            TransferJobState::Completed,
            "{:?}",
            done_b.grouped_exceptions()
        );
        assert_eq!(fs::read(dest.join("b.bin")).unwrap(), b"BBBB");
        assert_eq!(service.metrics_for_test().worker_starts, 2);
    }

    #[test]
    fn yield_skips_when_urgent_is_blocked_by_unrelated_running_volume() {
        let _guard = hook_test_lock();
        let _reset = ResetCoreUx4Hooks;
        let (dir, service, auth) = fixture();
        service.set_dispatch_limits_for_test(2, 1);
        let src = dir.path().join("src");
        let dest = dir.path().join("dest");
        fs::create_dir_all(&dest).unwrap();
        for name in ["a1.bin", "a2.bin", "b1.bin", "b2.bin", "c.bin"] {
            write(&src.join(name), format!("DATA-{name}").as_bytes());
        }
        let a = create_job_with_priority(
            &service,
            &auth,
            vec![src.join("a1.bin"), src.join("a2.bin")],
            &dest,
            5,
            1_986_400_000,
        );
        let b = create_job_with_priority(
            &service,
            &auth,
            vec![src.join("b1.bin"), src.join("b2.bin")],
            &dest,
            5,
            1_986_400_001,
        );
        let c = create_job_with_priority(
            &service,
            &auth,
            vec![src.join("c.bin")],
            &dest,
            9,
            1_986_400_002,
        );
        set_bottleneck_keys(&service, a, vec!["sim:vol-X"]);
        set_bottleneck_keys(&service, b, vec!["sim:vol-Y"]);
        set_bottleneck_keys(&service, c, vec!["sim:vol-Y"]);
        let gate_a = Gate::new();
        let gate_b = Gate::new();
        let order = Arc::new(Mutex::new(Vec::new()));
        let gate_a_hook = gate_a.clone();
        let gate_b_hook = gate_b.clone();
        let order_hook = order.clone();
        let target_a1 = dest.join("a1.bin");
        let target_b1 = dest.join("b1.bin");
        let scope = dest.clone();
        rc_core::ops::set_publication_hook_for_test(Some(Arc::new(move |point, path| {
            if point != PublicationPoint::AfterFinalExistenceCheck || !path.starts_with(&scope) {
                return;
            }
            let name = path.file_name().unwrap().to_string_lossy().to_string();
            if path == target_a1 {
                gate_a_hook.enter();
            } else if path == target_b1 {
                gate_b_hook.enter();
            }
            order_hook
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .push(name);
        })));
        service.start_job(&auth, a, 1_986_400_010).unwrap();
        service.start_job(&auth, b, 1_986_400_011).unwrap();
        assert!(gate_a.wait_entered(Duration::from_secs(5)));
        assert!(gate_b.wait_entered(Duration::from_secs(5)));
        service.start_job(&auth, c, 1_986_400_012).unwrap();
        assert_eq!(
            service.get_job(&auth, c).unwrap().unwrap().state(),
            TransferJobState::Queued
        );
        // Release A while B still owns volume Y: urgent C is blocked by B, not by A. A must not
        // yield/reload/restart; it finishes its second file in the same worker.
        gate_a.release();
        let done_a = wait(&service, &auth, a);
        assert_eq!(
            done_a.state(),
            TransferJobState::Completed,
            "{:?}",
            done_a.grouped_exceptions()
        );
        let metrics_after_a = service.metrics_for_test();
        assert_eq!(
            metrics_after_a.worker_starts, 2,
            "A and B initial workers only"
        );
        assert_eq!(
            metrics_after_a.yields, 0,
            "A did not uselessly yield for C blocked by B"
        );
        assert_eq!(
            service.get_job(&auth, c).unwrap().unwrap().state(),
            TransferJobState::Queued
        );
        // Release B: now releasing B would unblock C on Y, so B yields at its boundary, C publishes
        // next, then B resumes and completes its remaining file once.
        gate_b.release();
        let done_c = wait(&service, &auth, c);
        let done_b = wait(&service, &auth, b);
        assert_eq!(
            done_c.state(),
            TransferJobState::Completed,
            "{:?}",
            done_c.grouped_exceptions()
        );
        assert_eq!(
            done_b.state(),
            TransferJobState::Completed,
            "{:?}",
            done_b.grouped_exceptions()
        );
        let metrics = service.metrics_for_test();
        assert_eq!(metrics.worker_starts, 4, "A, B initial, C, B resumed");
        assert_eq!(
            metrics.yields, 1,
            "only B yielded for C on its own bottleneck"
        );
        assert_eq!(
            *order.lock().unwrap_or_else(|p| p.into_inner()),
            vec!["a1.bin", "a2.bin", "b1.bin", "c.bin", "b2.bin"]
        );
        assert_eq!(fs::read(dest.join("a2.bin")).unwrap(), b"DATA-a2.bin");
        assert_eq!(fs::read(dest.join("b2.bin")).unwrap(), b"DATA-b2.bin");
        assert_eq!(fs::read(dest.join("c.bin")).unwrap(), b"DATA-c.bin");
    }

    #[test]
    fn retry_delayed_urgent_candidate_does_not_trigger_yield_or_receive_ages() {
        let _guard = hook_test_lock();
        let _reset = ResetCoreUx4Hooks;
        let (dir, service, auth) = fixture();
        service.set_dispatch_limits_for_test(1, 1);
        let src = dir.path().join("src");
        let dest = dir.path().join("dest");
        fs::create_dir_all(&dest).unwrap();
        write(&src.join("a1.bin"), b"A1");
        write(&src.join("a2.bin"), b"A2");
        write(&src.join("c.bin"), b"C");
        let a = create_job_with_priority(
            &service,
            &auth,
            vec![src.join("a1.bin"), src.join("a2.bin")],
            &dest,
            5,
            1_986_500_000,
        );
        let c = create_job_with_priority(
            &service,
            &auth,
            vec![src.join("c.bin")],
            &dest,
            9,
            1_986_500_001,
        );
        let gate_a = Gate::new();
        let order = Arc::new(Mutex::new(Vec::new()));
        let gate_a_hook = gate_a.clone();
        let order_hook = order.clone();
        let target_a1 = dest.join("a1.bin");
        let scope = dest.clone();
        rc_core::ops::set_publication_hook_for_test(Some(Arc::new(move |point, path| {
            if point != PublicationPoint::AfterFinalExistenceCheck || !path.starts_with(&scope) {
                return;
            }
            if path == target_a1 {
                gate_a_hook.enter();
            }
            order_hook
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .push(path.file_name().unwrap().to_string_lossy().to_string());
        })));
        service.start_job(&auth, a, 1_986_500_010).unwrap();
        assert!(gate_a.wait_entered(Duration::from_secs(5)));
        service.start_job(&auth, c, 1_986_500_011).unwrap();
        let mut record = service.load_record(c).unwrap().unwrap();
        record.retry_ready_at = Some(runtime_now_secs() + 3600);
        service.save_record(&mut record).unwrap();
        gate_a.release();
        let done_a = service.wait_for_job(a).unwrap();
        assert_eq!(
            done_a.state(),
            TransferJobState::Completed,
            "{:?}",
            done_a.grouped_exceptions()
        );
        assert_eq!(fs::read(dest.join("a2.bin")).unwrap(), b"A2");
        let metrics = service.metrics_for_test();
        assert_eq!(
            metrics.worker_starts, 1,
            "ineligible retry candidate must not cause a yield"
        );
        assert_eq!(metrics.yields, 0);
        assert_eq!(
            service.get_job(&auth, c).unwrap().unwrap().state(),
            TransferJobState::Queued
        );
        {
            let dispatch = service
                .inner
                .dispatch
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            assert_eq!(
                dispatch.ready.get(&c).map(|entry| entry.skips).unwrap_or(0),
                0,
                "retry-ineligible job does not accumulate qualifying skips"
            );
        }
        let mut record = service.load_record(c).unwrap().unwrap();
        record.retry_ready_at = None;
        service.save_record(&mut record).unwrap();
        service.set_priority(&auth, c, 9, 1_986_500_012).unwrap();
        let done_c = service.wait_for_job(c).unwrap();
        assert_eq!(
            done_c.state(),
            TransferJobState::Completed,
            "{:?}",
            done_c.grouped_exceptions()
        );
        assert_eq!(
            *order.lock().unwrap_or_else(|p| p.into_inner()),
            vec!["a1.bin", "a2.bin", "c.bin"]
        );
        assert_eq!(service.metrics_for_test().worker_starts, 2);
    }

    #[test]
    fn fairness_tie_lets_older_priority_9_backlog_win_before_newer_low_job() {
        let _guard = hook_test_lock();
        let _reset = ResetCoreUx4Hooks;
        let (dir, service, auth) = fixture();
        service.set_dispatch_limits_for_test(1, 1);
        let src = dir.path().join("src");
        let dest = dir.path().join("dest");
        fs::create_dir_all(&dest).unwrap();
        write(&src.join("blocker.bin"), b"B");
        write(&src.join("low.bin"), b"L");
        let blocker = create_job_with_priority(
            &service,
            &auth,
            vec![src.join("blocker.bin")],
            &dest,
            9,
            1_986_600_000,
        );
        let mut older = Vec::new();
        for index in 0..20 {
            let name = format!("older-{index:02}.bin");
            write(&src.join(&name), b"O");
            older.push(create_job_with_priority(
                &service,
                &auth,
                vec![src.join(&name)],
                &dest,
                9,
                1_986_600_100 + index,
            ));
        }
        // Low job created AFTER the 20-job priority-9 backlog.
        let low = create_job_with_priority(
            &service,
            &auth,
            vec![src.join("low.bin")],
            &dest,
            0,
            1_986_600_500,
        );
        let mut newer = Vec::new();
        for index in 0..10 {
            let name = format!("newer-{index:02}.bin");
            write(&src.join(&name), b"N");
            newer.push(create_job_with_priority(
                &service,
                &auth,
                vec![src.join(&name)],
                &dest,
                9,
                1_986_600_600 + index,
            ));
        }
        let gate = Gate::new();
        let order = Arc::new(Mutex::new(Vec::new()));
        let gate_hook = gate.clone();
        let order_hook = order.clone();
        let target_blocker = dest.join("blocker.bin");
        let scope = dest.clone();
        rc_core::ops::set_publication_hook_for_test(Some(Arc::new(move |point, path| {
            if point != PublicationPoint::AfterFinalExistenceCheck || !path.starts_with(&scope) {
                return;
            }
            if path == target_blocker {
                gate_hook.enter();
            }
            order_hook
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .push(path.file_name().unwrap().to_string_lossy().to_string());
        })));
        service.start_job(&auth, blocker, 1_986_601_000).unwrap();
        assert!(gate.wait_entered(Duration::from_secs(5)));
        service.start_job(&auth, low, 1_986_601_001).unwrap();
        for (index, id) in older.iter().enumerate() {
            service
                .start_job(&auth, *id, 1_986_601_100 + index as i64)
                .unwrap();
        }
        for (index, id) in newer.iter().enumerate() {
            service
                .start_job(&auth, *id, 1_986_601_200 + index as i64)
                .unwrap();
        }
        gate.release();
        assert_eq!(
            wait(&service, &auth, low).state(),
            TransferJobState::Completed
        );
        for id in older
            .iter()
            .chain(newer.iter())
            .chain(std::iter::once(&blocker))
        {
            assert_eq!(
                wait(&service, &auth, *id).state(),
                TransferJobState::Completed
            );
        }
        let observed = order.lock().unwrap_or_else(|p| p.into_inner()).clone();
        assert_eq!(observed.len(), 32);
        assert_eq!(observed[0], "blocker.bin");
        assert!(
            observed[1..21]
                .iter()
                .all(|name| name.starts_with("older-")),
            "{observed:?}"
        );
        assert_eq!(
            observed[21], "low.bin",
            "even at effective priority 9 the older priority-9 backlog wins the created_at tie; low waits for all 20 older jobs: {observed:?}"
        );
        assert!(
            observed[22..].iter().all(|name| name.starts_with("newer-")),
            "{observed:?}"
        );
    }

    #[test]
    fn fairness_skips_exclude_jobs_blocked_by_unrelated_volume() {
        let _guard = hook_test_lock();
        let _reset = ResetCoreUx4Hooks;
        let (dir, service, auth) = fixture();
        service.set_dispatch_limits_for_test(2, 1);
        let src = dir.path().join("src");
        let dest = dir.path().join("dest");
        fs::create_dir_all(&dest).unwrap();
        for name in ["xb.bin", "low.bin", "y1.bin", "y2.bin"] {
            write(&src.join(name), b"DATA");
        }
        let blocker = create_job_with_priority(
            &service,
            &auth,
            vec![src.join("xb.bin")],
            &dest,
            9,
            1_986_700_000,
        );
        let low = create_job_with_priority(
            &service,
            &auth,
            vec![src.join("low.bin")],
            &dest,
            0,
            1_986_700_001,
        );
        let y1 = create_job_with_priority(
            &service,
            &auth,
            vec![src.join("y1.bin")],
            &dest,
            9,
            1_986_700_002,
        );
        let y2 = create_job_with_priority(
            &service,
            &auth,
            vec![src.join("y2.bin")],
            &dest,
            9,
            1_986_700_003,
        );
        set_bottleneck_keys(&service, blocker, vec!["sim:vol-X"]);
        set_bottleneck_keys(&service, low, vec!["sim:vol-X"]);
        set_bottleneck_keys(&service, y1, vec!["sim:vol-Y"]);
        set_bottleneck_keys(&service, y2, vec!["sim:vol-Y"]);
        let gate = Gate::new();
        let gate_hook = gate.clone();
        let target = dest.join("xb.bin");
        rc_core::ops::set_publication_hook_for_test(Some(Arc::new(move |point, path| {
            if point == PublicationPoint::AfterFinalExistenceCheck && path == target {
                gate_hook.enter();
            }
        })));
        service.start_job(&auth, blocker, 1_986_700_010).unwrap();
        assert!(gate.wait_entered(Duration::from_secs(5)));
        service.start_job(&auth, low, 1_986_700_011).unwrap();
        service.start_job(&auth, y1, 1_986_700_012).unwrap();
        let done_y1 = wait(&service, &auth, y1);
        assert_eq!(
            done_y1.state(),
            TransferJobState::Completed,
            "{:?}",
            done_y1.grouped_exceptions()
        );
        service.start_job(&auth, y2, 1_986_700_013).unwrap();
        let done_y2 = wait(&service, &auth, y2);
        assert_eq!(
            done_y2.state(),
            TransferJobState::Completed,
            "{:?}",
            done_y2.grouped_exceptions()
        );
        {
            let dispatch = service
                .inner
                .dispatch
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            assert_eq!(
                dispatch
                    .ready
                    .get(&low)
                    .map(|entry| entry.skips)
                    .unwrap_or(0),
                0,
                "low on blocked volume X was not eligible when Y jobs ran; no unrelated aging"
            );
        }
        assert_eq!(
            service.get_job(&auth, low).unwrap().unwrap().state(),
            TransferJobState::Queued
        );
        gate.release();
        assert_eq!(
            wait(&service, &auth, blocker).state(),
            TransferJobState::Completed
        );
        let done_low = wait(&service, &auth, low);
        assert_eq!(
            done_low.state(),
            TransferJobState::Completed,
            "{:?}",
            done_low.grouped_exceptions()
        );
        assert_eq!(fs::read(dest.join("low.bin")).unwrap(), b"DATA");
    }
}

#[cfg(test)]
mod coreux4_perf_tests {
    use super::super::{
        TransferWaitOutcome, set_dispatch_before_claim_hook_for_test,
        set_transfer_event_hook_for_test,
    };
    use super::*;
    use std::sync::{Arc, Condvar, Mutex};
    use std::time::{Duration, Instant};

    struct Gate {
        state: Mutex<(bool, bool)>,
        cv: Condvar,
    }

    impl Gate {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                state: Mutex::new((false, false)),
                cv: Condvar::new(),
            })
        }
        fn enter(&self) {
            let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
            state.0 = true;
            self.cv.notify_all();
            let deadline = Instant::now() + Duration::from_secs(10);
            while !state.1 {
                let now = Instant::now();
                if now >= deadline {
                    break;
                }
                let (guard, _) = self
                    .cv
                    .wait_timeout(state, (deadline - now).min(Duration::from_millis(50)))
                    .unwrap_or_else(|p| p.into_inner());
                state = guard;
            }
        }
        fn wait_entered(&self, timeout: Duration) -> bool {
            let deadline = Instant::now() + timeout;
            let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
            while !state.0 {
                let now = Instant::now();
                if now >= deadline {
                    return false;
                }
                let (guard, _) = self
                    .cv
                    .wait_timeout(state, (deadline - now).min(Duration::from_millis(50)))
                    .unwrap_or_else(|p| p.into_inner());
                state = guard;
            }
            true
        }
        fn release(&self) {
            self.state.lock().unwrap_or_else(|p| p.into_inner()).1 = true;
            self.cv.notify_all();
        }
    }

    struct ResetHooks;
    impl Drop for ResetHooks {
        fn drop(&mut self) {
            rc_core::ops::set_publication_hook_for_test(None);
            set_transfer_event_hook_for_test(None);
            set_dispatch_before_claim_hook_for_test(None);
        }
    }

    fn create_source_job(
        service: &FileTransferService,
        auth: &RoutingAuthorization,
        sources: Vec<PathBuf>,
        destination: &Path,
        priority: u8,
        now: i64,
    ) -> u64 {
        let mut request =
            TransferRequest::new(TransferKind::Copy, sources, destination.to_path_buf());
        request.options.priority = priority;
        request.options.max_attempts = 1;
        request.options.retry_backoff_ms = 0;
        service.create_job(auth, request, now).unwrap().id()
    }

    #[test]
    fn wait_for_job_uses_notification_and_cheap_state_not_full_job_polls() {
        let _guard = hook_test_lock();
        let _reset = ResetHooks;
        let (dir, service, auth) = fixture();
        service.set_dispatch_limits_for_test(1, 1);
        let src = dir.path().join("src");
        let dest = dir.path().join("dest");
        fs::create_dir_all(&dest).unwrap();
        write(&src.join("one.bin"), b"ONE");
        write(&src.join("two.bin"), b"TWO");
        let id = create_source_job(
            &service,
            &auth,
            vec![src.join("one.bin"), src.join("two.bin")],
            &dest,
            5,
            1_987_000_000,
        );
        let gate = Gate::new();
        let gate_hook = gate.clone();
        let target = dest.join("one.bin");
        rc_core::ops::set_publication_hook_for_test(Some(Arc::new(move |point, path| {
            if point == PublicationPoint::AfterFinalExistenceCheck && path == target {
                gate_hook.enter();
            }
        })));
        service.start_job(&auth, id, 1_987_000_001).unwrap();
        assert!(gate.wait_entered(Duration::from_secs(5)));
        service.reset_metrics_for_test();
        let service_wait = service.clone();
        let waiter = std::thread::spawn(move || {
            service_wait
                .wait_for_job_timeout(id, Duration::from_secs(5))
                .unwrap()
        });
        std::thread::sleep(Duration::from_millis(150));
        let waiting_metrics = service.metrics_for_test();
        assert_eq!(
            waiting_metrics.full_job_loads, 0,
            "waiting must not materialize the full job at polling frequency"
        );
        assert_eq!(
            waiting_metrics.item_rows_decoded, 0,
            "waiting must not decode item rows"
        );
        assert_eq!(waiting_metrics.job_records_decoded, 0);
        assert!(
            waiting_metrics.wait_poll_reads <= 12,
            "condvar wait bounds cheap checks: {}",
            waiting_metrics.wait_poll_reads
        );
        gate.release();
        let outcome = waiter.join().unwrap();
        let job = match outcome {
            TransferWaitOutcome::Finished(job) => job,
            other => panic!("expected finished, got {other:?}"),
        };
        assert_eq!(job.state(), TransferJobState::Completed);
        let finished_metrics = service.metrics_for_test();
        assert_eq!(
            finished_metrics.full_job_loads, 1,
            "exact detail loaded once at finish"
        );
        assert_eq!(finished_metrics.item_rows_decoded, 2);
        assert_eq!(job.succeeded_items, 2);
    }

    #[test]
    fn wait_in_another_service_instance_uses_bounded_fallback_and_returns_exact_job() {
        let _guard = hook_test_lock();
        let _reset = ResetHooks;
        let (dir, service, auth) = fixture();
        service.set_dispatch_limits_for_test(1, 1);
        let src = dir.path().join("src");
        let dest = dir.path().join("dest");
        fs::create_dir_all(&dest).unwrap();
        write(&src.join("cross.bin"), b"CROSS");
        let id = create_source_job(
            &service,
            &auth,
            vec![src.join("cross.bin")],
            &dest,
            5,
            1_987_100_000,
        );
        let gate = Gate::new();
        let gate_hook = gate.clone();
        let target = dest.join("cross.bin");
        rc_core::ops::set_publication_hook_for_test(Some(Arc::new(move |point, path| {
            if point == PublicationPoint::AfterFinalExistenceCheck && path == target {
                gate_hook.enter();
            }
        })));
        service.start_job(&auth, id, 1_987_100_001).unwrap();
        assert!(gate.wait_entered(Duration::from_secs(5)));
        let other = reopen_service(&dir);
        other.reset_metrics_for_test();
        let other_wait = other.clone();
        let waiter = std::thread::spawn(move || {
            other_wait
                .wait_for_job_timeout(id, Duration::from_secs(5))
                .unwrap()
        });
        let poll_deadline = Instant::now() + Duration::from_secs(3);
        while other.metrics_for_test().wait_poll_reads < 2 && Instant::now() < poll_deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        let while_waiting = other.metrics_for_test();
        assert_eq!(while_waiting.full_job_loads, 0);
        assert_eq!(while_waiting.item_rows_decoded, 0);
        assert!(
            while_waiting.wait_poll_reads >= 2 && while_waiting.wait_poll_reads < 20,
            "bounded cross-instance fallback poll count: {}",
            while_waiting.wait_poll_reads
        );
        gate.release();
        let outcome = waiter.join().unwrap();
        let job = match outcome {
            TransferWaitOutcome::Finished(job) => job,
            other => panic!("expected finished from cross-instance wait, got {other:?}"),
        };
        assert_eq!(job.state(), TransferJobState::Completed);
        assert_eq!(job.succeeded_items, 1);
        assert_eq!(job.record.id, id);
        assert_eq!(other.metrics_for_test().full_job_loads, 1);
    }

    #[test]
    fn summaries_aggregate_without_decoding_items_and_full_detail_is_on_demand() {
        let (dir, service, auth) = fixture();
        let src = dir.path().join("src");
        let dest = dir.path().join("dest");
        fs::create_dir_all(&dest).unwrap();
        let mut completed = Vec::new();
        for job_index in 0..6 {
            let mut sources = Vec::new();
            for file_index in 0..4 {
                let path = src.join(format!("j{job_index}-f{file_index}.bin"));
                write(&path, b"BODY");
                sources.push(path);
            }
            let id = create_source_job(
                &service,
                &auth,
                sources,
                &dest,
                5,
                1_987_200_000 + job_index,
            );
            service
                .start_job(&auth, id, 1_987_200_100 + job_index)
                .unwrap();
            let done = wait(&service, &auth, id);
            assert_eq!(done.state(), TransferJobState::Completed);
            completed.push(id);
        }
        service.reset_metrics_for_test();
        let summaries = service.list_job_summaries(&auth).unwrap();
        assert_eq!(summaries.len(), 6);
        let metrics = service.metrics_for_test();
        assert_eq!(
            metrics.item_rows_decoded, 0,
            "summary uses SQL aggregate, no item decode"
        );
        assert_eq!(metrics.item_loads, 0);
        assert_eq!(metrics.full_job_loads, 0);
        assert_eq!(metrics.job_summary_loads, 6);
        assert_eq!(summaries[0].succeeded_items, 4);
        assert_eq!(summaries[0].bytes_done, 16);

        // Cheap index refresh: no full job or item decode at all.
        service.reset_metrics_for_test();
        let index = service.list_job_summary_index(&auth).unwrap();
        assert_eq!(index.len(), 6);
        let index_metrics = service.metrics_for_test();
        assert_eq!(index_metrics.item_rows_decoded, 0);
        assert_eq!(index_metrics.full_job_loads, 0);
        assert_eq!(index_metrics.job_records_decoded, 0);
        assert_eq!(index_metrics.job_summary_loads, 0);
        assert_eq!(index_metrics.job_list_calls, 1);

        // Exact detail remains available on demand with all items.
        let detail = service.get_job(&auth, completed[0]).unwrap().unwrap();
        assert_eq!(detail.items.len(), 4);
        assert_eq!(service.metrics_for_test().full_job_loads, 1);
        assert_eq!(service.metrics_for_test().item_rows_decoded, 4);
    }

    #[test]
    fn urgent_document_passes_large_queue_with_completed_history() {
        let _guard = hook_test_lock();
        let _reset = ResetHooks;
        let (dir, service, auth) = fixture();
        service.set_dispatch_limits_for_test(1, 1);
        let src = dir.path().join("src");
        let dest = dir.path().join("dest");
        fs::create_dir_all(&dest).unwrap();
        // Existing completed history that must stay untouched and summarized.
        let mut history = Vec::new();
        for job_index in 0..5 {
            let mut sources = Vec::new();
            for file_index in 0..2 {
                let path = src.join(format!("history-{job_index}-{file_index}.bin"));
                write(&path, b"HIST");
                sources.push(path);
            }
            let id = create_source_job(
                &service,
                &auth,
                sources,
                &dest,
                5,
                1_987_300_000 + job_index,
            );
            service
                .start_job(&auth, id, 1_987_300_100 + job_index)
                .unwrap();
            assert_eq!(
                wait(&service, &auth, id).state(),
                TransferJobState::Completed
            );
            history.push(id);
        }
        let mut large_sources = Vec::new();
        for index in 0..80 {
            let path = src.join(format!("large-{index:02}.bin"));
            write(&path, b"LARGE");
            large_sources.push(path);
        }
        let large = create_source_job(&service, &auth, large_sources, &dest, 1, 1_987_301_000);
        write(&src.join("urgent.txt"), b"URGENT-DOC");
        let urgent = create_source_job(
            &service,
            &auth,
            vec![src.join("urgent.txt")],
            &dest,
            9,
            1_987_301_001,
        );
        let gate = Gate::new();
        let gate_hook = gate.clone();
        let order = Arc::new(Mutex::new(Vec::new()));
        let order_hook = order.clone();
        let scope = dest.clone();
        let target_first = dest.join("large-00.bin");
        rc_core::ops::set_publication_hook_for_test(Some(Arc::new(move |point, path| {
            if point != PublicationPoint::AfterFinalExistenceCheck || !path.starts_with(&scope) {
                return;
            }
            if path == target_first {
                gate_hook.enter();
            }
            order_hook
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .push(path.file_name().unwrap().to_string_lossy().to_string());
        })));
        service.start_job(&auth, large, 1_987_302_000).unwrap();
        assert!(gate.wait_entered(Duration::from_secs(5)));
        service.start_job(&auth, urgent, 1_987_302_001).unwrap();
        assert_eq!(
            service.get_job(&auth, urgent).unwrap().unwrap().state(),
            TransferJobState::Queued
        );
        gate.release();
        let urgent_done = wait(&service, &auth, urgent);
        let large_done = wait(&service, &auth, large);
        assert_eq!(
            urgent_done.state(),
            TransferJobState::Completed,
            "{:?}",
            urgent_done.grouped_exceptions()
        );
        assert_eq!(
            large_done.state(),
            TransferJobState::Completed,
            "{:?}",
            large_done.grouped_exceptions()
        );
        assert_eq!(large_done.succeeded_items, 80);
        assert_eq!(urgent_done.succeeded_items, 1);
        let observed = order.lock().unwrap_or_else(|p| p.into_inner()).clone();
        assert_eq!(observed.len(), 81);
        assert_eq!(observed[0], "large-00.bin");
        assert_eq!(
            observed[1], "urgent.txt",
            "urgent document at next verified boundary: {observed:?}"
        );
        assert!(
            observed[2..].iter().all(|name| name.starts_with("large-")),
            "{observed:?}"
        );
        for id in history {
            let summary = service.get_job_summary(&auth, id).unwrap().unwrap();
            assert_eq!(summary.state(), TransferJobState::Completed);
            assert_eq!(summary.succeeded_items, 2);
            assert_eq!(summary.failed_items, 0);
        }
        assert_eq!(fs::read(dest.join("urgent.txt")).unwrap(), b"URGENT-DOC");
        assert_eq!(fs::read(dest.join("large-79.bin")).unwrap(), b"LARGE");
        assert_eq!(service.metrics_for_test().yields, 1);
        assert_eq!(
            service.metrics_for_test().worker_starts,
            8,
            "5 history + large initial/resumed + urgent"
        );
    }

    #[test]
    fn changed_publish_persist_boundary_reopens_then_resumes_without_recopy() {
        let (dir, service, auth) = fixture();
        let src = dir.path().join("new-version.txt");
        let dest = dir.path().join("boundary-dest");
        fs::create_dir_all(&dest).unwrap();
        write(&src, b"NEW-VERSION");
        write(&dest.join("new-version.txt"), b"OLD-VERSION");
        let mut request = TransferRequest::new(TransferKind::Copy, vec![src.clone()], dest.clone());
        request.options.overwrite = OverwriteMode::Overwrite;
        request.options.max_attempts = 1;
        let job = service.create_job(&auth, request, 1_987_400_000).unwrap();
        let id = job.id();
        let target = dest.join("new-version.txt");
        // Exact persisted boundary produced after the published marker is saved and the proven
        // backup has been removed, but before the combined terminal-success update: target holds
        // verified new bytes, backup is gone, item is still Running/published, source remains.
        write(&target, b"NEW-VERSION");
        let ghost_backup = dest.join(".ghost-backup");
        assert!(!ghost_backup.exists());
        let mut record = service.load_record(id).unwrap().unwrap();
        let mut items = service.load_items(id).unwrap();
        assert_eq!(items.len(), 1);
        let item = &mut items[0];
        item.state = TransferItemState::Running;
        item.published = true;
        item.recovery_phase = "published".into();
        item.backup_path = Some(ghost_backup.clone());
        item.stage_path = None;
        item.stage_identity = None;
        item.source_removed = false;
        item.published_snapshot = Some(serde_json::to_string(&snapshot_path(&target)).unwrap());
        item.updated_at = 1_987_400_001;
        service.persist_item(item).unwrap();
        record.state = TransferJobState::Running;
        record.submitted = true;
        record.executor = None;
        record.reason = None;
        service.save_record(&mut record).unwrap();

        let reopened = reopen_service(&dir);
        reopened.reconcile_startup(1_987_400_010).unwrap();
        let after = reopened.get_job(&auth, id).unwrap().unwrap();
        assert_eq!(after.record.state, TransferJobState::Paused);
        assert_eq!(after.record.reason.as_deref(), Some("interrupted"));
        assert!(!after.record.submitted);
        assert_eq!(after.items[0].state, TransferItemState::Succeeded);
        assert_eq!(fs::read(&target).unwrap(), b"NEW-VERSION");
        assert_eq!(fs::read(&src).unwrap(), b"NEW-VERSION");
        assert!(!ghost_backup.exists());
        assert_no_temp_files(&dest);

        reopened.resume_job(&auth, id, 1_987_400_011).unwrap();
        let done = wait(&reopened, &auth, id);
        assert_eq!(
            done.state(),
            TransferJobState::Completed,
            "{:?}",
            done.grouped_exceptions()
        );
        assert_eq!(done.succeeded_items, 1);
        assert_eq!(fs::read(&target).unwrap(), b"NEW-VERSION");
        assert_eq!(fs::read(&src).unwrap(), b"NEW-VERSION");
        assert_eq!(reopened.metrics_for_test().worker_starts, 1);
        assert_no_temp_files(&dest);
    }
}
